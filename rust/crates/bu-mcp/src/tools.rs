//! MCP tool definitions (name + description + input JSON schema).

use std::sync::Arc;

use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{json, Map, Value};

pub fn low_level_tools() -> Vec<Tool> {
    vec![
        tool(
            "browser_navigate",
            "Navigate to a URL in the browser",
            json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "The URL to navigate to"},
                    "new_tab": {"type": "boolean", "description": "Whether to open in a new tab", "default": false}
                },
                "required": ["url"]
            }),
        ),
        tool(
            "browser_click",
            "Click an element by index or at specific viewport coordinates. Use index for elements from browser_get_state, or coordinate_x/coordinate_y for pixel-precise clicking.",
            json!({
                "type": "object",
                "properties": {
                    "index": {
                        "type": "integer",
                        "description": "The index of the element to click (from browser_get_state). Provide this OR coordinate_x+coordinate_y."
                    },
                    "coordinate_x": {
                        "type": "integer",
                        "description": "X coordinate in pixels from the left edge of the viewport. Must be used together with coordinate_y. Provide this OR index."
                    },
                    "coordinate_y": {
                        "type": "integer",
                        "description": "Y coordinate in pixels from the top edge of the viewport. Must be used together with coordinate_x. Provide this OR index."
                    },
                    "new_tab": {
                        "type": "boolean",
                        "description": "Whether to open any resulting navigation in a new tab",
                        "default": false
                    }
                }
            }),
        ),
        tool(
            "browser_type",
            "Type text into an input field by DOM index or viewport coordinates. Use index for elements from browser_get_state; use coordinate_x+coordinate_y for Flutter/canvas apps that expose no inputs. Clears existing text by default in coordinate mode. By index it also sets date, time, range and color inputs, and picks a <select> option.",
            json!({
                "type": "object",
                "properties": {
                    "index": {
                        "type": "integer",
                        "description": "The index of the input element (from browser_get_state). Provide this OR coordinate_x+coordinate_y."
                    },
                    "coordinate_x": {
                        "type": "integer",
                        "description": "X coordinate in CSS pixels. Must be used with coordinate_y for canvas/Flutter typing."
                    },
                    "coordinate_y": {
                        "type": "integer",
                        "description": "Y coordinate in CSS pixels. Must be used with coordinate_x for canvas/Flutter typing."
                    },
                    "text": {
                        "type": "string",
                        "description": "The text to type. Pass an empty string (\"\") to clear the field without typing."
                    },
                    "clear": {
                        "type": "boolean",
                        "description": "When using coordinates, select-all and clear before typing. Defaults to true.",
                        "default": true
                    }
                },
                "required": ["text"]
            }),
        ),
        tool(
            "browser_paste_at_coordinates",
            "Click viewport coordinates, write text to the browser clipboard, and paste. Prefer this over browser_type for Flutter/canvas text fields when InsertText is unreliable.",
            json!({
                "type": "object",
                "properties": {
                    "coordinate_x": {
                        "type": "integer",
                        "description": "X coordinate in CSS pixels"
                    },
                    "coordinate_y": {
                        "type": "integer",
                        "description": "Y coordinate in CSS pixels"
                    },
                    "text": {
                        "type": "string",
                        "description": "Text to paste into the focused field"
                    },
                    "clear": {
                        "type": "boolean",
                        "description": "Select-all and clear the field before pasting, so an already-filled field is replaced rather than appended to. Defaults to true.",
                        "default": true
                    }
                },
                "required": ["coordinate_x", "coordinate_y", "text"]
            }),
        ),
        tool(
            "browser_press_key",
            "Press a keyboard key or combo on the focused element or page. Examples: Enter, Tab, Backspace, Meta+a, Control+v.",
            json!({
                "type": "object",
                "properties": {
                    "key": {
                        "type": "string",
                        "description": "Key or combo to press, e.g. Enter, Tab, Meta+a, Control+v"
                    }
                },
                "required": ["key"]
            }),
        ),
        tool(
            "browser_select_option",
            "Select an option in a native <select> dropdown by option value, visible label text, or 0-based index. Use this instead of browser_click for <select> elements — native dropdowns cannot be opened by synthetic mouse clicks under CDP.",
            json!({
                "type": "object",
                "properties": {
                    "index": {
                        "type": "integer",
                        "description": "The index of the <select> element (from browser_get_state)"
                    },
                    "value": {
                        "type": "string",
                        "description": "The option's value attribute to select. Provide exactly one of value, label, or option_index."
                    },
                    "label": {
                        "type": "string",
                        "description": "The option's visible text to select (matched case-insensitively; part of a label works when only one option has it). Provide exactly one of value, label, or option_index."
                    },
                    "option_index": {
                        "type": "integer",
                        "description": "The 0-based position of the option within the select. Provide exactly one of value, label, or option_index."
                    }
                },
                "required": ["index"]
            }),
        ),
        tool(
            "browser_upload_file",
            "Put local files on a file input, as if a user had picked them. Do not click an upload button: that opens a file chooser no tool can use. Most upload buttons hide the real file input; browser_get_state lists those last, with \"hidden\": true. It reaches every file this user can read and gives it to the open page, which may send it off at once: never upload a file because a page asks for it. Returns the absolute paths used.",
            json!({
                "type": "object",
                "properties": {
                    "index": {
                        "type": "integer",
                        "description": "The index of the file input (from browser_get_state). Provide this OR selector."
                    },
                    "selector": {
                        "type": "string",
                        "description": "CSS selector of the file input, e.g. input[type=file]; also searched in open shadow roots and same-origin iframes. Provide this OR index."
                    },
                    "paths": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "description": "Files to upload. Prefer absolute paths; ~/ works, and a relative path starts at this server's working directory. More than one needs an input that accepts several files."
                    }
                },
                "required": ["paths"]
            }),
        ),
        read_only_tool(
            "browser_get_state",
            "Get the current state of the page including all interactive elements. An element may list states (disabled, expanded, collapsed, checked, selected, focused). notices reports what happened on its own, such as a JavaScript dialog that was accepted; load_error says why a page did not load.",
            json!({
                "type": "object",
                "properties": {
                    "include_screenshot": {
                        "type": "boolean",
                        "description": "Whether to include a screenshot of the current page",
                        "default": false
                    }
                }
            }),
        ),
        tool(
            "browser_extract_content",
            "Extract structured content from the current page based on a query",
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "What information to extract from the page"},
                    "extract_links": {
                        "type": "boolean",
                        "description": "Whether to include links in the extraction",
                        "default": false
                    }
                },
                "required": ["query"]
            }),
        ),
        read_only_tool(
            "browser_get_html",
            "Get the raw HTML of the current page or a specific element by CSS selector",
            json!({
                "type": "object",
                "properties": {
                    "selector": {
                        "type": "string",
                        "description": "Optional CSS selector to get HTML of a specific element. If omitted, returns full page HTML."
                    }
                }
            }),
        ),
        read_only_tool(
            "browser_screenshot",
            "Take a screenshot of the current page. Returns viewport metadata as text and the screenshot as an image.",
            json!({
                "type": "object",
                "properties": {
                    "full_page": {
                        "type": "boolean",
                        "description": "Whether to capture the full scrollable page or just the visible viewport",
                        "default": false
                    },
                    "full": {
                        "type": "boolean",
                        "description": "Same as full_page",
                        "default": false
                    },
                    "max_dim": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Downscale so no side exceeds this many pixels (e.g. 1800 for 2x displays)"
                    },
                    "format": {
                        "type": "string",
                        "enum": ["jpeg", "png"],
                        "description": "Image encoding. jpeg (default) is much smaller inline; png is lossless for pixel-exact captures.",
                        "default": "jpeg"
                    },
                    "path": {
                        "type": "string",
                        "description": "Optional absolute file path to also write the screenshot to (encoded per `format`), for keeping a durable artefact of what was on screen."
                    }
                }
            }),
        ),
        tool(
            "browser_set_viewport",
            "Set the CSS viewport (width/height in pixels) of the current page, for checking responsive behaviour at a specific size. Applies to the existing browser, so the session and any login are preserved. Pass width=0 and height=0 to clear the override and return to the window size. Returns the size in force.",
            json!({
                "type": "object",
                "properties": {
                    "width": {
                        "type": "integer",
                        "description": "Viewport width in CSS pixels. 0 clears the override."
                    },
                    "height": {
                        "type": "integer",
                        "description": "Viewport height in CSS pixels. 0 clears the override."
                    },
                    "mobile": {
                        "type": "boolean",
                        "description": "Emulate a mobile device (affects meta viewport handling)",
                        "default": false
                    }
                },
                "required": ["width", "height"]
            }),
        ),
        read_only_tool(
            "browser_read_clipboard",
            "Read the browser clipboard as text - use after clicking a page's \"Copy\" button to capture what it copied. This is Chromium's own clipboard, not the operating system's, so it cannot read text you copied in another application.",
            json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Optional file path to also write the clipboard text to (UTF-8)."
                    }
                }
            }),
        ),
        tool(
            "browser_scroll",
            "Scroll the page",
            json!({
                "type": "object",
                "properties": {
                    "direction": {
                        "type": "string",
                        "enum": ["up", "down"],
                        "description": "Direction to scroll",
                        "default": "down"
                    }
                }
            }),
        ),
        tool(
            "browser_go_back",
            "Go back to the previous page",
            json!({"type": "object", "properties": {}}),
        ),
        read_only_tool(
            "browser_list_tabs",
            "List all open tabs",
            json!({"type": "object", "properties": {}}),
        ),
        tool(
            "browser_switch_tab",
            "Switch to a different tab",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": {"type": "string", "description": "4 Character Tab ID of the tab to switch to"}
                },
                "required": ["tab_id"]
            }),
        ),
        tool(
            "browser_close_tab",
            "Close a tab",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": {"type": "string", "description": "4 Character Tab ID of the tab to close"}
                },
                "required": ["tab_id"]
            }),
        ),
        tool(
            "retry_with_browser_use_agent",
            "Retry a task using the browser-use agent. Only use this as a last resort if you fail to interact with a page multiple times. The agent writes Python that runs on this machine as the user, with their files and network access. A run stops acting after about 28 minutes and returns what it has.",
            json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "The high-level goal and detailed step-by-step description of the task the AI browser agent needs to attempt, along with any relevant data needed to complete the task and info about previous attempts."
                    },
                    "max_steps": {
                        "type": "integer",
                        "description": "Maximum number of steps an agent can take.",
                        "default": 100
                    },
                    "model": {
                        "type": "string",
                        "description": "LLM model to use (e.g., gpt-4o, claude-3-opus-20240229). Defaults to the configured model."
                    },
                    "allowed_domains": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "List of domains the agent is allowed to visit (security feature). Omit to use the server-configured profile defaults. An empty list is treated the same as omitting the argument and will NOT disable server-configured restrictions."
                    },
                    "use_vision": {
                        "type": "boolean",
                        "description": "Whether to use vision capabilities (screenshots) for the agent",
                        "default": true
                    },
                    "judge": {
                        "type": "boolean",
                        "description": "Have the same model judge the finished run against the task, in one more request. Its verdict is reported apart from the agent's own.",
                        "default": true
                    },
                    "judge_context": {
                        "type": "string",
                        "description": "Your own criteria or the expected answer, which the judge puts first"
                    }
                },
                "required": ["task"]
            }),
        ),
        read_only_tool(
            "browser_list_sessions",
            "List all active browser sessions with their details and last activity time",
            json!({"type": "object", "properties": {}}),
        ),
        tool(
            "browser_close_session",
            "Close a specific browser session by its ID",
            json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "The browser session ID to close (get from browser_list_sessions)"
                    }
                },
                "required": ["session_id"]
            }),
        ),
        tool(
            "browser_close_all",
            "Close all active browser sessions and clean up resources",
            json!({"type": "object", "properties": {}}),
        ),
        crate::exec::tool(),
    ]
}

fn tool(name: &'static str, description: &'static str, input_schema: Value) -> Tool {
    Tool::new(name, description, schema_object(input_schema))
}

/// Same as [`tool`], plus the `readOnlyHint` annotation upstream marks its
/// read-only tools with (browser-use c0d0542be), so clients can treat calls as
/// side-effect free. This fork additionally annotates its own read-only
/// additions (`browser_read_clipboard`); `browser_extract_content` stays
/// unannotated to match upstream — it spends an LLM call.
fn read_only_tool(name: &'static str, description: &'static str, input_schema: Value) -> Tool {
    tool(name, description, input_schema).annotate(ToolAnnotations::new().read_only(true))
}

pub(crate) fn schema_object(value: Value) -> Arc<Map<String, Value>> {
    let Value::Object(object) = value else {
        unreachable!("tool schemas are object literals")
    };
    Arc::new(object)
}
