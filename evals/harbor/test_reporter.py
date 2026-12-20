"""Regression tests for counting turns from fallback JSONL logs."""

import json
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from harbor.models.trial.result import TrialResult

harbor_dir = str(Path(__file__).resolve().parent)
if harbor_dir not in sys.path:
    sys.path.insert(0, harbor_dir)

from reporter import trial_turns


class TestTrialTurns(unittest.TestCase):
    def setUp(self):
        self.job_dir = Path(self.enterContext(TemporaryDirectory()))
        self.trial = TrialResult.model_construct(trial_name="trial")
        self.agent_dir = self.job_dir / self.trial.trial_name / "agent"
        self.agent_dir.mkdir(parents=True)

    def write_log(self, name, events, newline="\n"):
        rows = [json.dumps(event, ensure_ascii=False) for event in events]
        (self.agent_dir / name).write_text(
            newline.join(rows) + newline, encoding="utf-8", newline=""
        )

    def test_goose_unicode_separators(self):
        for content in ("a\u2028b\u2029c", "a\u2028b", "a\u2029b", "a\u0085b"):
            with self.subTest(content=ascii(content)):
                self.write_log(
                    "goose.txt",
                    [
                        {
                            "type": "message",
                            "message": {"role": "assistant", "id": "1", "content": content},
                        },
                        {
                            "type": "message",
                            "message": {"role": "assistant", "id": "2", "content": "done"},
                        },
                    ],
                )
                self.assertEqual(trial_turns(self.trial, self.job_dir), 2)

    def test_goose_crlf_and_streamed_chunks(self):
        self.write_log(
            "goose.txt",
            [
                {
                    "type": "message",
                    "message": {"role": "assistant", "id": mid, "content": content},
                }
                for mid, content in [("1", "first"), ("1", "second"), ("2", "done")]
            ],
            newline="\r\n",
        )
        self.assertEqual(trial_turns(self.trial, self.job_dir), 2)

    def test_pi_unicode_separators(self):
        for content in ("a\u2028b\u2029c", "a\u2028b", "a\u2029b", "a\u0085b"):
            with self.subTest(content=ascii(content)):
                self.write_log(
                    "pi.txt",
                    [
                        {"type": "turn_start", "content": content},
                        {"type": "turn_start", "content": "done"},
                    ],
                )
                self.assertEqual(trial_turns(self.trial, self.job_dir), 2)

    def test_pi_crlf(self):
        self.write_log(
            "pi.txt",
            [{"type": "turn_start"}, {"type": "turn_start"}],
            newline="\r\n",
        )
        self.assertEqual(trial_turns(self.trial, self.job_dir), 2)

    def test_fallback_logs_use_utf8_with_cp936_default(self):
        read_text = Path.read_text

        def read_with_cp936_default(path, encoding=None, **kwargs):
            if encoding is None:
                encoding = "cp936"
            return read_text(path, encoding=encoding, **kwargs)

        content = 'a\u2028"quoted"'
        logs = {
            "goose.txt": [
                {
                    "type": "message",
                    "message": {"role": "assistant", "id": "1", "content": content},
                },
                {"type": "message", "message": {"role": "assistant", "id": "2"}},
            ],
            "pi.txt": [
                {"type": "turn_start", "content": content},
                {"type": "turn_start"},
            ],
        }
        for name, events in logs.items():
            with self.subTest(name=name):
                self.write_log(name, events)
                with patch.object(Path, "read_text", read_with_cp936_default):
                    self.assertEqual(trial_turns(self.trial, self.job_dir), 2)
            (self.agent_dir / name).unlink()
