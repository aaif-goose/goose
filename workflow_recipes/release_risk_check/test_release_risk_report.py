import subprocess
import sys

import release_risk_report as rr

SAMPLE = "订单号 城市 café 🎉"


def test_run_gh_decodes_gh_output_as_utf8(monkeypatch):
    real_run = subprocess.run

    def fake_run(cmd, *args, **kwargs):
        payload = repr(SAMPLE.encode("utf-8"))
        script = "import sys; sys.stdout.buffer.write(%s)" % payload
        return real_run([sys.executable, "-c", script], *args, **kwargs)

    monkeypatch.setattr(rr.subprocess, "run", fake_run)
    assert rr.run_gh(["pr", "view", "1"]) == SAMPLE


def test_write_report_writes_utf8(tmp_path):
    writer = getattr(rr, "write_report", None)
    assert writer is not None, "write_report() helper is missing"
    target = tmp_path / "report.md"
    body = "# 报告\n" + SAMPLE + "\n"
    writer(str(target), body)
    # read_text(encoding="utf-8") round-trips only if the file was written as
    # UTF-8; the legacy code page cannot even encode the emoji in SAMPLE.
    assert target.read_text(encoding="utf-8") == body
