"""Fork policies on top of upstream: a publish is never cancelled midway, and telemetry is opt-in without content."""

from pathlib import Path

import yaml

from browser_use.config import CONFIG
from browser_use.telemetry.views import CONTENT_FIELDS, AgentTelemetryEvent

ROOT = Path(__file__).resolve().parents[2]


def test_publish_is_serialized_and_never_cancelled():
	workflow = yaml.safe_load((ROOT / '.github/workflows/publish.yml').read_text())
	assert workflow['concurrency'] == {'group': 'publish-${{ github.repository }}', 'cancel-in-progress': False}


def test_the_lockfile_is_tracked_and_the_image_installs_from_it():
	assert '\nuv.lock\n' not in (ROOT / '.gitignore').read_text()
	dockerfile = (ROOT / 'Dockerfile').read_text()
	assert 'COPY pyproject.toml uv.lock ' in dockerfile and 'uv sync --all-extras --locked' in dockerfile


def test_telemetry_is_off_unless_asked_for(monkeypatch):
	monkeypatch.delenv('ANONYMIZED_TELEMETRY', raising=False)
	assert CONFIG.ANONYMIZED_TELEMETRY is False


def test_opted_in_telemetry_carries_no_browsing_or_result_content():
	event = AgentTelemetryEvent(
		version='1', source='git', urls_visited=['https://private.test/a'], domains=['private.test'], final_result='secret answer'
	)
	assert not CONTENT_FIELDS & event.properties.keys()
	assert 'private.test' not in str(event.properties) and 'secret answer' not in str(event.properties)
