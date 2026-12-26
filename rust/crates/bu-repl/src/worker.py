"""The persistent Python REPL behind browser_exec and the agent's code cells.

One file, standard library only, Python 3.9 or newer: it is embedded in the browser-use-rs binary. The host (bu-repl)
owns the browser connection and answers every request, so helpers never talk to Chrome themselves. Messages are JSON
lines on two private pipes; each request carries an id, because cells and their threads call helpers concurrently.
"""

import sys

sys.path.pop(0)  # this file's directory; the working directory goes last, after the imports (main)

import ast
import asyncio
import base64
import concurrent.futures
import contextlib
import dataclasses
import datetime
import email.message
import gzip
import importlib
import inspect
import io
import itertools
import json
import math
import mimetypes
import os
import pprint
import queue
import re
import signal
import sysconfig
import tempfile
import threading
import time
import traceback
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from urllib.parse import urlparse

MAX_OUTPUT_CHARS = 12_000
MAX_ERROR_CHARS = 2_000  # of a traceback, next to output that was cut
CDP_TIMEOUT_S = 20.0
SCREENSHOT_TIMEOUT_S = 60.0
HIDDEN_CAPTURE_TRY_S = 10.0  # a hidden tab's first capture try; Linux headless never answers it
PAGE_INFO_ROOT_WAIT_S = 5.0
MAX_IMAGES_PER_CELL = 4
MAX_IMAGE_SIDE = 2048
MAX_IMAGE_BYTES = 5_000_000
UPLOAD_PART = 750_000
_INSTALL_DIRS = [sysconfig.get_path(name) for name in ('stdlib', 'platstdlib', 'purelib', 'platlib')]
# with symlinks resolved too: Homebrew reports one spelling and runs from the other
INSTALLED = tuple({p for d in _INSTALL_DIRS if d for p in (d, os.path.realpath(d))} | {os.path.dirname(os.__file__)})
CORE_HELPERS = """Core helpers: new_tab(url), goto_url(url), page_info(), capture_screenshot(),
  click_at_xy(x, y), type_text(text), fill_input(selector, text), press_key(key),
  scroll(x, y), js(code), cdp(method, ...), wait_for_load(), wait_for_element(selector),
  list_tabs(), switch_tab(target), close_tab(target)"""

AGENT = False  # the agent's mode: last-expression echo, top-level await, images; else browser_exec's plain exec()
STATE = Path('.')
_out = None
_write_lock = threading.Lock()
_ids = itertools.count(1)
_waiting = {}  # request id -> the queue its caller waits on
_cells = {}  # cell number -> cell whose end the host has not acknowledged yet, oldest first
_collected = 0  # id of the last collect answered
_local = threading.local()  # .buffer: where the cell running on this thread prints
_newest = None  # the cell images go to
_ns = {'__name__': '__main__'}
_loop = None


class BrowserUnavailable(RuntimeError):
    """No browser could be started or attached."""


class BrowserConnectionLost(ConnectionError):
    """The browser went away, or its connection closed."""


class ResponseTimeout(TimeoutError):
    pass


# --- requests to the host ---
def _post(message):
    line = json.dumps(message, allow_nan=False).encode() + b'\n'
    with _write_lock:
        _out.write(line)
        _out.flush()


def _ask(op, **fields):
    request = next(_ids)
    box = _waiting[request] = queue.SimpleQueue()
    try:
        _post({'type': op, 'id': request, **fields})
        reply = box.get()
    finally:
        del _waiting[request]
    kind, detail = reply.get('kind'), reply.get('error')
    if kind is None:
        return reply.get('result')
    if kind == 'dialog':
        d, tab = detail['dialog'], detail.get('tab')
        text = (
            f'A JavaScript {d.get("type") or "dialog"} is open{f" in tab {tab}" if tab else ""} '
            f'({str(d.get("message", ""))[:200]!r}): the page is frozen until it is handled. Accept or dismiss it: '
            f'{f"switch_tab({tab!r}), then " if tab else ""}cdp("Page.handleJavaScriptDialog", accept=True) (or '
            'accept=False; promptText="..." for a prompt).'
        )
        raise RuntimeError(f'{detail["cause"]}. {text}' if detail.get('cause') else text)
    raise {
        'timeout': ResponseTimeout,
        'blocked': PermissionError,
        'browser': BrowserUnavailable,
        'lost': BrowserConnectionLost,
        'url': urllib.error.URLError,
    }.get(kind, RuntimeError)(detail if isinstance(detail, str) else str(detail))


def _cdp(method, session_id=None, _timeout=CDP_TIMEOUT_S, **params):
    return _ask('cdp', method=method, params=params, session_id=session_id, timeout=_timeout)


def cdp(method, session_id=None, _response_timeout=None, **params):
    """Raw CDP. cdp('Page.navigate', url='...'), cdp('DOM.getDocument', depth=-1)."""
    if not isinstance(session_id, (str, type(None))):
        raise TypeError(
            "cdp(): CDP parameters are keywords, as in cdp('DOM.getDocument', depth=-1); the second argument is a session id"
        )
    params.pop('nativeVirtualKeyCode', None)  # macOS Chrome reads the Windows code as a Mac one and opens its help page
    if method == 'Page.captureScreenshot':
        result = _capture(session_id, _response_timeout or SCREENSHOT_TIMEOUT_S, params)
        if AGENT and result.get('data'):
            _add_image(base64.b64decode(result['data']))
        return result
    timeout = _response_timeout or CDP_TIMEOUT_S
    if method == 'DOM.setFileInputFiles':
        node = {k: params[k] for k in ('backendNodeId', 'nodeId') if k in params}
        target = params.get('objectId') or _cdp('DOM.resolveNode', session_id, timeout, **node)['object']['objectId']
        _set_files(session_id, target, params.get('files') or [])
        return {}
    return _cdp(method, session_id, timeout, **params)


def _capture(session_id, timeout, params):
    """Page.captureScreenshot. A hidden tab may never answer it (Linux headless), so it gets a short first try and only
    then becomes the visible tab: one that does capture is never activated, which would switch the person's tab."""
    hidden = False
    if session_id is None:
        with contextlib.suppress(Exception):  # unknown: capture as for a visible tab
            state = _cdp('Runtime.evaluate', None, 5.0, expression='document.visibilityState', returnByValue=True)
            hidden = state['result'].get('value') == 'hidden'
    if not hidden:
        return _cdp('Page.captureScreenshot', session_id, timeout, **params)
    try:
        return _cdp('Page.captureScreenshot', None, min(timeout, HIDDEN_CAPTURE_TRY_S), **params)
    except TimeoutError:
        pass
    _cdp('Target.activateTarget', targetId=current_tab()['targetId'])
    return _cdp('Page.captureScreenshot', None, timeout, **params)


def drain_events():
    """The browser's CDP events since the last call, oldest first (at most 500)."""
    return _ask('drain_events')


# --- JavaScript ---
def _js_snippet(expression, limit=160):
    snippet = expression.strip().replace('\n', '\\n')
    return snippet[: limit - 3] + '...' if len(snippet) > limit else snippet


def _js_exception_description(result, details):
    desc = result.get('description')
    exc = details.get('exception') if details else None
    if not desc and isinstance(exc, dict):
        desc = exc.get('description')
        if desc is None and 'value' in exc:
            desc = str(exc['value'])
        if desc is None:
            desc = exc.get('className')
    if not desc and details:
        desc = details.get('text')
    return desc or 'JavaScript evaluation failed'


def _unserializable(value):
    if value in ('NaN', 'Infinity', '-Infinity', '-0'):
        return float(value)
    return int(value[:-1]) if value.endswith('n') else value


def _runtime_value(response, expression):
    result = response.get('result', {})
    details = response.get('exceptionDetails')
    if details or result.get('subtype') == 'error':
        line, col = (details or {}).get('lineNumber'), (details or {}).get('columnNumber')
        loc = f' at line {line}, column {col}' if line is not None and col is not None else ''
        desc = _js_exception_description(result, details)
        raise RuntimeError(f'JavaScript evaluation failed{loc}: {desc}; expression: {_js_snippet(expression)}')
    if 'unserializableValue' in result:
        return _unserializable(result['unserializableValue'])
    return result.get('value')


def _evaluate(expression, session_id):
    try:
        r = cdp('Runtime.evaluate', session_id, expression=expression, returnByValue=True, awaitPromise=True)
    except TimeoutError as e:
        raise RuntimeError(f'Runtime.evaluate timed out; expression: {_js_snippet(expression)}') from e
    return _runtime_value(r, expression)


def js(expression, target_id=None):
    """Run JS in the current tab, or inside a cross-origin iframe with target_id=iframe_target(url).

    The expression runs as is; if Chrome reports an illegal top-level `return`, it is retried inside a function, so
    both `document.title` and `const x = 1; return x` work. Promises are awaited. Beware: target_id=None, which
    iframe_target() returns when nothing matches, runs in the top page."""
    session = cdp('Target.attachToTarget', targetId=target_id, flatten=True)['sessionId'] if target_id else None
    try:
        try:
            result = _evaluate(expression, session)
        except RuntimeError as e:
            if 'Illegal return statement' not in str(e):
                raise
            result = _evaluate(f'(function(){{{expression}}})()', session)
    except BaseException:
        if session:
            with contextlib.suppress(Exception):  # never replaces the evaluation error
                _detach(session)
        raise
    if session:
        _detach(session)
    return result


def _detach(session):
    try:
        cdp('Target.detachFromTarget', sessionId=session)
    except RuntimeError as e:
        text = str(e).lower()  # Chrome already dropped it: the iframe navigated or closed
        if 'no session with given id' not in text and 'session with given id not found' not in text:
            raise


# --- navigation / page ---
def goto_url(url):
    """Navigate the current tab. Returns once the navigation commits, before the page loads: wait_for_load() next.
    A DNS or TLS failure does not raise: it is in the result's errorText."""
    return cdp('Page.navigate', url=url)


_PAGE_INFO_JS = (
    '(()=>{const d=document.documentElement;return d&&JSON.stringify({url:location.href,title:document.title,'
    'w:innerWidth,h:innerHeight,sx:scrollX,sy:scrollY,pw:d.scrollWidth,ph:d.scrollHeight})})()'
)


def page_info():
    """{url, title, w, h, sx, sy, pw, ph}: viewport, scroll and page size in CSS pixels.

    With a native dialog open it returns {'dialog': {type, message, ...}} instead: the page is frozen until it is
    handled. Right after a navigation it waits up to 5 s for the new document's <html>."""
    deadline = time.monotonic() + PAGE_INFO_ROOT_WAIT_S
    while True:
        if dialog := _ask('dialog'):
            return {'dialog': dialog}
        try:
            raw = js(_PAGE_INFO_JS)
        except RuntimeError:
            if dialog := _ask('dialog'):  # it opened in between
                return {'dialog': dialog}
            raise
        if raw:
            return json.loads(raw)
        if time.monotonic() >= deadline:
            raise RuntimeError(
                f'page_info(): the page has no <html> element after {PAGE_INFO_ROOT_WAIT_S:g}s (still loading); '
                'call page_info() again'
            )
        time.sleep(0.05)


# --- input ---
def click_at_xy(x, y, button='left', clicks=1):
    """Click at viewport CSS pixels; reaches through iframes and shadow DOM."""
    cdp('Input.dispatchMouseEvent', type='mousePressed', x=x, y=y, button=button, clickCount=clicks)
    cdp('Input.dispatchMouseEvent', type='mouseReleased', x=x, y=y, button=button, clickCount=clicks)


def type_text(text):
    """Insert text into the focused element, without key events and without clearing it."""
    cdp('Input.insertText', text=text)


def fill_input(selector, text, clear_first=True, timeout=0.0):
    """Focus an input, clear it, type with real key events, then fire input and change, for framework-managed fields.
    timeout>0 waits for the element first. Raises RuntimeError when it is not found."""
    element = f'document.querySelector({json.dumps(selector)})'
    if (timeout > 0 and not wait_for_element(selector, timeout)) or not js(
        f'(()=>{{const e={element};if(!e)return false;e.focus();return true;}})()'
    ):
        raise RuntimeError(f'fill_input: element not found: {selector!r}')
    if clear_first:
        # not press_key('a', ...): its char event would type an "a" instead of selecting all
        agent = cdp('Browser.getVersion').get('userAgent', '')
        meta = 4 if 'Mac OS X' in agent or 'Macintosh' in agent else 2
        key = {'key': 'a', 'code': 'KeyA', 'modifiers': meta, 'windowsVirtualKeyCode': 65}
        cdp('Input.dispatchKeyEvent', type='rawKeyDown', commands=['SelectAll'], **key)
        cdp('Input.dispatchKeyEvent', type='keyUp', **key)
        press_key('Backspace')
    for ch in text:
        press_key(ch)
    js(
        f"(()=>{{const e={element};if(!e)return;e.dispatchEvent(new Event('input',{{bubbles:true}}));"
        "e.dispatchEvent(new Event('change',{bubbles:true}));})();"
    )


_KEYS = {  # key -> (windowsVirtualKeyCode, code, text)
    'Enter': (13, 'Enter', '\r'), 'Tab': (9, 'Tab', '\t'), 'Backspace': (8, 'Backspace', ''),
    'Escape': (27, 'Escape', ''), 'Delete': (46, 'Delete', ''), ' ': (32, 'Space', ' '),
    'ArrowLeft': (37, 'ArrowLeft', ''), 'ArrowUp': (38, 'ArrowUp', ''), 'ArrowRight': (39, 'ArrowRight', ''),
    'ArrowDown': (40, 'ArrowDown', ''), 'Home': (36, 'Home', ''), 'End': (35, 'End', ''),
    'PageUp': (33, 'PageUp', ''), 'PageDown': (34, 'PageDown', ''),
}  # fmt: skip
_PUNCTUATION = {
    '`': ('Backquote', 192), '-': ('Minus', 189), '=': ('Equal', 187), '[': ('BracketLeft', 219),
    ']': ('BracketRight', 221), '\\': ('Backslash', 220), ';': ('Semicolon', 186), "'": ('Quote', 222),
    ',': ('Comma', 188), '.': ('Period', 190), '/': ('Slash', 191),
}  # fmt: skip
_SHIFTED = dict(zip('~!@#$%^&*()_+{}|:"<>?', "`1234567890-=[]\\;',./"))


def _physical_key(char):
    """(virtual key, code, needs shift) on a US layout; no key for accents, CJK or emoji, which still insert text."""
    base = _SHIFTED.get(char, char)
    shift = char in _SHIFTED or char.isupper()
    if base.isascii() and base.isalpha():
        return ord(base.upper()), f'Key{base.upper()}', shift
    if base.isascii() and base.isdigit():
        return ord(base), f'Digit{base}', shift
    if base in _PUNCTUATION:
        code, vk = _PUNCTUATION[base]
        return vk, code, shift
    return 0, '', False


def press_key(key, modifiers=0):
    """One key press: 'Enter', 'Tab', 'ArrowDown', 'a', '.'. Modifiers bitfield: 1=Alt, 2=Ctrl, 4=Meta(Cmd), 8=Shift."""
    shortcut = modifiers & (1 | 2 | 4)
    if key in _KEYS:
        vk, code, text = _KEYS[key]
    elif len(key) == 1:
        text = key
        vk, code, shift = _physical_key(key)
        if shift and not shortcut:
            modifiers |= 8
    else:
        vk, code, text = 0, key, ''
    base = {'key': key, 'code': code, 'modifiers': modifiers, 'windowsVirtualKeyCode': vk}
    printable = len(key) == 1 and not shortcut
    cdp('Input.dispatchKeyEvent', type='keyDown', **base, **({'text': text} if text and not printable else {}))
    if printable:
        cdp('Input.dispatchKeyEvent', type='char', text=text, **base)
    cdp('Input.dispatchKeyEvent', type='keyUp', **base)


def scroll(x, y, dy=-300, dx=0):
    """A mouse wheel turn at a point. dy>0 scrolls down: scroll(x, y, dy=600); the default scrolls up."""
    cdp('Input.dispatchMouseEvent', type='mouseWheel', x=x, y=y, deltaX=dx, deltaY=dy)


def dispatch_key(selector, key='Enter', event='keypress'):
    """Dispatch a synthetic DOM KeyboardEvent on the matched element, for sites that ignore real key input."""
    code = _KEYS[key][0] if key in _KEYS else ord(key) if len(key) == 1 else 0
    init = json.dumps({'key': key, 'code': key, 'keyCode': code, 'which': code, 'bubbles': True})
    js(
        f'(()=>{{const e=document.querySelector({json.dumps(selector)});'
        f'if(e){{e.focus();e.dispatchEvent(new KeyboardEvent({json.dumps(event)},{init}));}}}})()'
    )


# --- screenshots ---
def _scaled(full, limit):
    """Capture parameters that keep the longest side within limit: Chrome scales, as there is no image library here."""
    m = cdp('Page.getLayoutMetrics')
    v, c = m['cssVisualViewport'], m['cssContentSize']
    x, y, w, h = (0, 0, c['width'], c['height']) if full else (v['pageX'], v['pageY'], v['clientWidth'], v['clientHeight'])
    longest = max(w, h) * js('devicePixelRatio')
    if longest <= limit:
        return {}
    return {'clip': {'x': x, 'y': y, 'width': w, 'height': h, 'scale': limit / longest}}


def capture_screenshot(path=None, full=False, max_dim=None):
    """Save a PNG of the viewport (full=True: the whole page) and return its path. max_dim limits the longest side."""
    path = path or str(STATE / 'shot.png')
    params = _scaled(full, max_dim) if max_dim else {}
    try:
        r = cdp('Page.captureScreenshot', format='png', captureBeyondViewport=full, **params)
    except TimeoutError as e:
        raise RuntimeError(f'Page.captureScreenshot timed out after {SCREENSHOT_TIMEOUT_S:g}s') from e
    Path(path).write_bytes(base64.b64decode(r['data']))
    return path


def _image_size(data):
    """(width, height) of a PNG, JPEG or WebP, else None. Read from the header; model APIs refuse other formats."""
    if data[:8] == b'\x89PNG\r\n\x1a\n':
        return int.from_bytes(data[16:20], 'big'), int.from_bytes(data[20:24], 'big')
    if data[:4] == b'RIFF' and data[8:12] == b'WEBP':
        if data[12:16] == b'VP8X':
            return int.from_bytes(data[24:27], 'little') + 1, int.from_bytes(data[27:30], 'little') + 1
        if data[12:16] == b'VP8L':
            bits = int.from_bytes(data[21:25], 'little')
            return (bits & 0x3FFF) + 1, (bits >> 14 & 0x3FFF) + 1
        return int.from_bytes(data[26:28], 'little') & 0x3FFF, int.from_bytes(data[28:30], 'little') & 0x3FFF
    if data[:2] == b'\xff\xd8':
        at = 2
        while at + 9 < len(data) and data[at] == 0xFF:
            marker, size = data[at + 1], int.from_bytes(data[at + 2 : at + 4], 'big')
            if 0xC0 <= marker <= 0xCF and marker not in (0xC4, 0xC8, 0xCC):
                return int.from_bytes(data[at + 7 : at + 9], 'big'), int.from_bytes(data[at + 5 : at + 7], 'big')
            at += 2 + size
    return None


def _add_image(data):
    size = _image_size(data)
    if len(_newest.images) >= MAX_IMAGES_PER_CELL:
        print(f'[image dropped: {MAX_IMAGES_PER_CELL} per call max]')
    elif size is None:
        print('[image dropped: not a PNG, JPEG or WebP image]')
    elif max(size) > MAX_IMAGE_SIDE or len(data) > MAX_IMAGE_BYTES:
        print(
            f'[image dropped: {size[0]}x{size[1]} px, {len(data):,} bytes; at most {MAX_IMAGE_SIDE} px a side and '
            f'{MAX_IMAGE_BYTES:,} bytes. screenshot(full=True) or max_dim={MAX_IMAGE_SIDE} fits]'
        )
    else:
        _newest.images.append(base64.b64encode(data).decode())
        return True
    return False


def screenshot(full=False):
    """Capture the current tab (JPEG) and show it to the model. Returns the file path."""
    shots = STATE / 'screenshots'
    shots.mkdir(exist_ok=True)
    scaled = _scaled(full, MAX_IMAGE_SIDE)
    r = cdp('Page.captureScreenshot', format='jpeg', quality=70, captureBeyondViewport=full, **scaled)
    path = shots / f'{len(list(shots.iterdir())):04d}.jpg'
    path.write_bytes(base64.b64decode(r['data']))
    return str(path)


def show_image(path):
    """Show an image file (png, jpeg or webp) to the model."""
    return _add_image(Path(path).read_bytes())


# --- tabs ---
def _target_id(target):
    return (target.get('targetId') or target.get('target_id')) if isinstance(target, dict) else target


def list_tabs(include_chrome=True):
    """Every tab: targetId, title, url, and owner 'you' for the ones you opened or switched to."""
    internal = ('chrome://', 'chrome-untrusted://', 'devtools://', 'chrome-extension://', 'about:')
    return [t for t in _ask('tabs') if include_chrome or not t['url'].startswith(internal)]


def current_tab():
    """{targetId, target_id, url, title} of your current tab."""
    return _ask('current_tab')


def ensure_real_tab():
    """Your current tab, opening one if you have none."""
    return current_tab()


def new_tab(url='about:blank'):
    """Open a tab and make it current; an empty current tab is reused for a url. Returns its target id."""
    # opened blank, then navigated: a url passed to Target.createTarget let wait_for_load() see the blank page as loaded
    target = _ask('new_tab', url=str(url))
    if url != 'about:blank':
        goto_url(url)
    if not AGENT:  # the agent sees the returned id as the cell's last value
        print(f'new_tab: {target} {url}')
    return target


def switch_tab(target, activate=None):
    """Make a tab current: a target id or a dict from list_tabs(). activate: also make it Chrome's visible tab (the
    default only in this server's own browser). A dict whose tab has moved on raises tab-changed."""
    url = target.get('url') if isinstance(target, dict) else None
    return _ask('switch_tab', target_id=_target_id(target), url=url, activate=activate)


def activate_tab(target):
    """Make a tab the visible one in Chrome, without making it your current one."""
    target_id = _target_id(target)
    cdp('Target.activateTarget', targetId=target_id)
    return target_id


def close_tab(target=None):
    """Close one of your tabs, the current one by default."""
    return _ask('close_tab', target_id=_target_id(target))


def iframe_target(url_substr):
    """The first cross-origin iframe inside the current tab whose URL contains url_substr, for js(..., target_id=...).
    None when there is none, and js(..., target_id=None) runs in the top page: check it first."""
    return _ask('iframe_target', url=url_substr)


# --- waiting ---
def wait(seconds=1.0):
    time.sleep(seconds)


def _poll(check, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return True
        time.sleep(0.3)
    return False


def wait_for_load(timeout=15.0):
    """Wait until document.readyState is 'complete'. False on timeout."""
    return _poll(lambda: js('document.readyState') == 'complete', timeout)


def wait_for_element(selector, timeout=10.0, visible=False):
    """Wait until the selector matches in the top document, for content rendered after load. visible=True also requires
    it to be displayed. False on timeout."""
    found = f'document.querySelector({json.dumps(selector)})'
    if visible:
        check = (
            f"(()=>{{const e={found};if(!e)return false;if(typeof e.checkVisibility==='function')"
            'return e.checkVisibility({checkOpacity:true,checkVisibilityCSS:true});const s=getComputedStyle(e);'
            "return s.display!=='none'&&s.visibility!=='hidden'&&s.opacity!=='0'})()"
        )
    else:
        check = f'!!{found}'
    return _poll(lambda: js(check), timeout)


def wait_for_network_idle(timeout=10.0, idle_ms=500):
    """Wait until no request is in flight and no Network event arrived for idle_ms. False on timeout. Consumes
    drain_events(). Workers' scripts and cross-origin iframes finish elsewhere and are not waited for."""
    start = last = time.monotonic()
    inflight = {}  # requestId -> (frameId, loaderId)
    remote = set()  # frames now in another process
    session = _ask('session')
    while time.monotonic() < start + timeout:
        for event in drain_events():
            if event['session_id'] != session:
                continue
            method, params = event['method'], event['params']
            if method.startswith('Network.'):
                last = time.monotonic()
            if method == 'Network.requestWillBeSent':
                if params.get('loaderId') != '' and params.get('frameId') not in remote:
                    inflight[params.get('requestId')] = params.get('frameId'), params.get('loaderId')
            elif method in ('Network.loadingFinished', 'Network.loadingFailed'):
                inflight.pop(params.get('requestId'), None)
            elif method == 'Page.frameDetached' and params.get('reason') == 'swap':
                remote.add(params.get('frameId'))
                inflight = {r: of for r, of in inflight.items() if of[0] != params.get('frameId')}
            elif method == 'Page.frameAttached':
                remote.discard(params.get('frameId'))
            elif method == 'Page.frameNavigated':
                # Chrome does not say what became of the requests of a page whose process went with it.
                frame = params['frame']
                inflight = {
                    r: of
                    for r, of in inflight.items()
                    if of[1] == frame['loaderId'] or (frame.get('parentId') and of[0] != frame['id'])
                }
        if not inflight and (time.monotonic() - last) * 1000 >= idle_ms:
            return True
        time.sleep(0.1)
    return False


# --- files and HTTP ---
_FIND = """(() => {
    const q = r => { let el = r.querySelector(%s);
        for (const e of r.querySelectorAll('*')) el ||= (e.shadowRoot && q(e.shadowRoot)) || (e.contentDocument && q(e.contentDocument));
        return el; };
    return q(document);
})()"""
_SIZES = 'function () { return Array.from(this.files || [], f => f.size) }'
_PUT = """function (key, i, n, b64) {
    const w = this.ownerDocument.defaultView;
    ((w[key] ||= [])[i] ||= [])[n] = Uint8Array.from(atob(b64), c => c.charCodeAt(0));
}"""
_SET = """function (key, meta) {
    const w = this.ownerDocument.defaultView, parts = w[key] || [];
    delete w[key];
    const dt = new DataTransfer();
    meta.forEach(([name, type], i) => dt.items.add(new File(parts[i] || [], name, {type})));
    this.files = dt.files;
    this.dispatchEvent(new Event('input', {bubbles: true}));
    this.dispatchEvent(new Event('change', {bubbles: true}));
    return this.files.length;
}"""


def _local_files(path):
    """Absolute paths of existing files. Chrome accepts any string and then uploads an empty file."""
    out = []
    for p in [path] if isinstance(path, (str, os.PathLike)) else path:
        full = Path(p).expanduser().resolve()
        if not full.is_file():
            raise FileNotFoundError(f'upload_file: {str(p)!r} is not a file ({full})')
        out.append(str(full))
    return out


def _set_files(session, node, path, through_page=False):
    """Set files on the input `node`; returns how many it holds. A browser on another host cannot read local paths: when
    the input does not end up with files of the same sizes, their bytes go through the page instead."""
    paths = _local_files(path)

    def call(function, *args):
        r = _cdp(
            'Runtime.callFunctionOn', session, objectId=node, functionDeclaration=function,
            arguments=[{'value': a} for a in args], returnByValue=True,
        )  # fmt: skip
        if details := r.get('exceptionDetails'):
            why = details.get('exception', {}).get('description') or details.get('text', 'the page refused the files')
            raise RuntimeError(f'upload_file: {why.splitlines()[0]}')
        return r.get('result', {}).get('value')

    if call('function () { return this.type }') != 'file':
        raise RuntimeError('upload_file: this element is not a file input')
    if not through_page:
        with contextlib.suppress(RuntimeError):
            _cdp('DOM.setFileInputFiles', session, objectId=node, files=paths)
            if call(_SIZES) == [os.path.getsize(p) for p in paths]:
                return len(paths)
    files = [Path(p).read_bytes() for p in paths]
    key = f'__buUpload{os.urandom(4).hex()}'
    parts = [(i, n, at) for i, data in enumerate(files) for n, at in enumerate(range(0, len(data), UPLOAD_PART))]
    set_count = None
    try:
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            list(pool.map(lambda p: call(_PUT, key, *p[:2], base64.b64encode(files[p[0]][p[2] : p[2] + UPLOAD_PART]).decode()), parts))
        set_count = call(_SET, key, [[Path(p).name, mimetypes.guess_type(p)[0] or 'application/octet-stream'] for p in paths])
        return set_count
    finally:
        if set_count is None:  # else _SET removed the parts
            with contextlib.suppress(Exception):
                call('function (key) { delete this.ownerDocument.defaultView[key] }', key)


def upload_file(target, path):
    """Set local file(s) on a file input. target: a CSS selector (open shadow roots and same-origin iframes included) or
    a backendNodeId. path: one path or a list, relative to the working directory. Returns the number of files."""
    if isinstance(target, str):
        node = cdp('Runtime.evaluate', expression=_FIND % json.dumps(target))['result'].get('objectId')
        if not node:
            raise RuntimeError(f'no element for {target}')
    else:
        node = cdp('DOM.resolveNode', backendNodeId=target)['object']['objectId']
    return _set_files(None, node, path)


def http_get(url, headers=None, timeout=20.0):
    """Plain HTTP from this machine, without the browser's cookies or proxy. Returns str, or bytes when the body is not
    UTF-8 text (zip, pdf, image). A status of 400 or above raises urllib.error.HTTPError. For more than 100 MB, or a
    site with a certificate from a private authority, use urllib."""
    sent = {'User-Agent': 'Mozilla/5.0', 'Accept-Encoding': 'gzip', **(headers or {})}
    r = _ask('http_get', url=str(url), headers={k: str(v) for k, v in sent.items()}, timeout=timeout)
    data = base64.b64decode(r['body'])
    received = email.message.Message()
    for name, value in r['headers']:
        received[name] = value
    if received.get('Content-Encoding') == 'gzip':
        data = gzip.decompress(data)
    if r['status'] >= 400:
        raise urllib.error.HTTPError(r['url'], r['status'], r['reason'], received, io.BytesIO(data))
    try:
        return data.decode()
    except UnicodeDecodeError:
        return data


def downloads():
    """Files the browser finished downloading: [{'name', 'size', 'path'}]."""
    return _ask('downloads')


# --- delivery ---
def _jsonable(value):
    if hasattr(value, 'model_dump'):
        return value.model_dump(mode='json')
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return {f.name: getattr(value, f.name) for f in dataclasses.fields(value)}
    if isinstance(value, (datetime.date, datetime.time)):
        return value.isoformat()
    if isinstance(value, (set, frozenset, tuple)):
        return list(value)
    return str(value)


def _rounded(text):
    """The first whole number in this JSON that the host would round, since it keeps 64 bits."""
    found = []
    json.loads(text, parse_int=lambda digits: -(2**63) <= int(digits) < 2**64 or found.append(digits))
    return found[0] if found else None


def checkpoint(filename, value, partial=False):
    """Atomically save JSON to a file. partial=True also makes it the run's fallback result."""

    def write(path, content):
        path.parent.mkdir(parents=True, exist_ok=True)
        temp = path.with_name(path.name + '.tmp')
        temp.write_text(json.dumps(content, ensure_ascii=False, indent=1, default=_jsonable), encoding='utf-8')
        os.replace(temp, path)

    write(Path(filename), value)
    if partial:
        text = json.dumps(value, default=_jsonable)
        # a number the host would round keeps its digits in the text
        write(STATE / 'partial.json', {'file': str(filename), 'value': json.dumps(text) if _rounded(text) else text})
    return str(filename)


# --- cells ---
class _Cell:
    def __init__(self, n):
        self.n = n
        self.buffer = io.StringIO()
        self.started = time.monotonic()
        self.ended = self.value = None
        self.failed = self.reported = False
        self.error = ''
        self.images = []
        self.shown = self.sent = 0


class _CellStream:
    """Stands in for sys.stdout and sys.stderr: a cell's thread prints into its own buffer, any other thread into the
    server's stderr, so a late print never lands in another call's result."""

    def __init__(self, stream):
        self.stream = stream

    def __getattr__(self, name):
        return getattr(getattr(_local, 'buffer', None) or self.stream, name)


def _clipped(text, error):
    """Long output is cut, but never the reason why the cell failed."""
    if len(text) <= MAX_OUTPUT_CHARS:
        return text
    with tempfile.NamedTemporaryFile(
        'w', encoding='utf-8', errors='replace', newline='', prefix='browser_exec_', suffix='.txt', delete=False
    ) as f:
        f.write(text)
    cut = _cut(text, f.name)
    return f'{cut}\n{error[-MAX_ERROR_CHARS:]}' if error else cut


def _cut(text, path):
    return f'{text[:MAX_OUTPUT_CHARS]}\n[Truncated. Full captured output: {path}]'


def _traceback(e, hidden):
    """The traceback without frames of files under `hidden`, in the whole chain of causes."""
    top = traceback.TracebackException(type(e), e, e.__traceback__)
    todo, seen = [top], set()
    while todo:
        t = todo.pop()
        if t is not None and id(t) not in seen:
            seen.add(id(t))
            t.stack = traceback.StackSummary.from_list([f for f in t.stack if not f.filename.startswith(hidden)])
            todo += [t.__cause__, t.__context__]
    return ''.join(top.format())


def _error(e):
    if isinstance(e, BrowserUnavailable):
        return f'Error: {e}\n'
    if isinstance(e, BrowserConnectionLost):
        return f'BrowserConnectionLost: {e}\n'
    if AGENT:
        if isinstance(e, (SystemExit, KeyboardInterrupt)):
            return f'{type(e).__name__} ignored; the REPL keeps running.'
        return _traceback(e, (__file__, *INSTALLED)).strip()
    text = _traceback(e, (__file__,))
    frames = traceback.extract_tb(e.__traceback__)
    if isinstance(e, NameError) and frames and frames[-1].filename == '<string>':
        if name := getattr(e, 'name', None) or (re.search(r"name '(\w+)'", str(e)) or [None, None])[1]:
            text += (
                f"'{name}' is not defined here (browser_click and the other browser_* tools are separate MCP tools, not "
                f'Python functions).\n{CORE_HELPERS}\n'
            )
    return text


def _display(value):
    if value is not None:
        print(value if isinstance(value, str) else pprint.pformat(value, width=120, sort_dicts=False))


def _compile(code, name):
    """Agent cells: top-level await, and the last expression is displayed."""
    flags = ast.PyCF_ALLOW_TOP_LEVEL_AWAIT
    tree = compile(code, name, 'exec', flags=ast.PyCF_ONLY_AST | flags, dont_inherit=True)
    if tree.body and isinstance(tree.body[-1], ast.Expr):
        last = tree.body[-1]
        call = ast.copy_location(ast.Call(ast.Name('__bu_display', ast.Load()), [last.value], []), last.value)
        tree.body[-1] = ast.copy_location(ast.Expr(call), last)
        ast.fix_missing_locations(tree)
    return compile(tree, name, 'exec', flags=flags, dont_inherit=True)


def _evaluated(code):
    value = eval(code, _ns)
    return _loop.run_until_complete(value) if code.co_flags & inspect.CO_COROUTINE else value


@contextlib.contextmanager
def _into_file(path):
    """fds 1 and 2 go to the cell's file, so subprocess output is captured and a killed cell leaves what it printed."""
    saved = os.dup(1), os.dup(2)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_APPEND, 0o600)
    os.dup2(fd, 1)
    os.dup2(fd, 2)
    os.close(fd)
    try:
        yield
    finally:
        sys.stdout.flush()
        sys.stderr.flush()
        for fd, target in zip(saved, (1, 2)):
            os.dup2(fd, target)
            os.close(fd)


def _run(cell, op, code):
    try:
        if op == 'eval':
            code = compile(code, '<finish>', 'eval', flags=ast.PyCF_ALLOW_TOP_LEVEL_AWAIT, dont_inherit=True)
            # as text: the host cannot read every value, and must still be able to read the message
            value = json.dumps(_evaluated(code), allow_nan=False, default=_jsonable)
            if number := _rounded(value):
                cell.failed = True
                return (
                    f'this value cannot be delivered as it is: {number[:80]} needs more than 64 bits and would be '
                    'rounded. Deliver json.dumps(...) of it, or str(...) of the number.'
                )
            cell.value = value
        elif AGENT:
            _evaluated(_compile(code, f'<cell {cell.n}>'))
        else:
            exec(compile(code, '<string>', 'exec', dont_inherit=True), _ns)
    except BaseException as e:
        cell.failed = True
        return _error(e)
    return ''


def _run_cell(cell, op, code):
    try:
        if AGENT:
            asyncio.set_event_loop(_loop)
            path = STATE / 'cells' / f'{cell.n:04d}.txt'
            with _into_file(path):
                error = _run(cell, op, code)
            with open(path, encoding='utf-8', errors='replace', newline='') as f:
                text = f.read(MAX_OUTPUT_CHARS + 1)
            if len(text) > MAX_OUTPUT_CHARS:
                text = _cut(text, path)
            else:
                path.unlink()
            cell.buffer.write(f'{text}\nError: {error}'.lstrip('\n') if error else text)
        else:
            _local.buffer = cell.buffer
            cell.error = _run(cell, op, code)
            cell.buffer.write(cell.error)
    except BaseException as e:  # - the runner itself: a full disk, say
        cell.failed = True
        cell.buffer.write(f'{type(e).__name__}: {e}')
    finally:
        cell.ended = time.monotonic()
        _post({'type': 'done', 'n': cell.n})


def _collect(request, acknowledged):
    """What every cell printed since the last reply the host received, and whether it ended. A reply the host never got
    (a cancelled call, a worker too busy to answer in time) is not acknowledged, and its output is sent again."""
    global _collected
    if acknowledged == _collected:
        for cell in list(_cells.values()):
            cell.shown = cell.sent
            if cell.reported:
                del _cells[cell.n]
    _collected = request
    report = []
    for cell in list(_cells.values()):
        ended = cell.ended  # read before the output: an ended cell's output is complete
        text = cell.buffer.getvalue()
        new, cell.sent, cell.reported = text[cell.shown :], len(text), ended is not None
        report.append(
            {
                'n': cell.n,
                'output': new if AGENT else _clipped(new, cell.error),
                'ended': cell.reported,
                'failed': cell.failed,
                'seconds': (ended or time.monotonic()) - cell.started,
                'images': cell.images if cell.reported else [],
                'value': cell.value,
            }
        )
    _post({'type': 'collected', 'id': request, 'cells': report})


def _start(message):
    global _newest
    if sys.stdin.closed:  # by exit(); help() and input() want one
        sys.stdin = open(os.devnull)
    cell = _newest = _cells[message['n']] = _Cell(message['n'])
    threading.Thread(target=_run_cell, args=(cell, message['op'], message['code']), daemon=True, name='browser-exec').start()


HELPERS = (
    cdp, js, goto_url, page_info, click_at_xy, type_text, fill_input, press_key, scroll, dispatch_key,
    capture_screenshot, new_tab, switch_tab, current_tab, list_tabs, close_tab, ensure_real_tab, activate_tab,
    iframe_target, wait, wait_for_load, wait_for_element, wait_for_network_idle, drain_events, upload_file, http_get,
)  # fmt: skip
AGENT_HELPERS = (screenshot, show_image, checkpoint, downloads)
MODULES = (base64, importlib, json, math, mimetypes, os, sys, time, urllib, Path, urlparse)


def main():
    global AGENT, STATE, _out, _loop
    # the control pipes move to descriptors no child process inherits; cells get /dev/null and the server's stderr
    control = os.fdopen(os.dup(0), 'rb')
    _out = os.fdopen(os.dup(1), 'wb')
    os.dup2(os.open(os.devnull, os.O_RDONLY), 0)
    os.dup2(2, 1)
    init = json.loads(control.readline())
    AGENT, STATE = init['agent'], Path(init['state'])
    for name in ('stdout', 'stderr'):
        getattr(sys, name).reconfigure(line_buffering=True, errors='replace')
        if not AGENT:
            setattr(sys, name, _CellStream(getattr(sys, name)))
    _loop = asyncio.new_event_loop()
    _ns.update({m.__name__: m for m in MODULES + HELPERS + (AGENT_HELPERS if AGENT else ())}, __bu_display=_display)
    with contextlib.suppress(OSError):  # last: a json.py in the working directory must not replace the standard one
        sys.path.append(os.getcwd())
    _post({'type': 'ready'})
    for line in control:
        message = json.loads(line)
        if message['op'] == 'reply':
            if box := _waiting.get(message['id']):
                box.put(message)
        elif message['op'] == 'collect':
            _collect(message['id'], message['ack'])
        else:
            _start(message)
    # the server is gone, however it ended: nothing a cell started may keep driving the browser
    if os.getpgrp() == os.getpid():
        os.killpg(os.getpid(), signal.SIGKILL)
    os._exit(1)


if __name__ == '__main__':
    main()
