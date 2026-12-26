"""Run the legacy entry point with state, downloads and app access replaced."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "libexec/preview-apps/update-preview-apps.py"


class KritaFreeze(unittest.TestCase):
    def setUp(self):
        spec = importlib.util.spec_from_file_location("preview_apps", SCRIPT)
        self.app = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.app)
        self.read = self.enterContext(patch.object(self.app, "state_read", return_value={}))
        self.update = self.enterContext(patch.object(self.app, "check_krita"))
        self.enterContext(patch.object(sys, "platform", "darwin"))

    def invoke(self, *args):
        log = io.StringIO()
        with patch.object(sys, "argv", [str(SCRIPT), *args]), contextlib.redirect_stdout(log):
            self.assertEqual(self.app.main(), 0)
        return log.getvalue()

    def test_unattended_and_combined_flags_stop_before_reading_state(self):
        for extra in [(), ("--apply",), ("--bootstrap-krita",), ("--initialize",)]:
            self.assertIn("SKIPPED", self.invoke("--topgrade", *extra))
        self.read.assert_not_called()
        self.update.assert_not_called()

    def test_one_explicit_opt_in_does_not_persist(self):
        self.invoke("--topgrade", "--enable-krita-updates")
        self.assertIn("SKIPPED", self.invoke("--topgrade"))
        self.read.assert_called_once()
        self.update.assert_called_once()

    def test_manual_check_and_tourbox_are_separate(self):
        with patch.object(self.app, "check_tourbox") as tourbox:
            self.invoke("--verify-krita")
            self.invoke("--apply-tourbox")
        self.update.assert_called_once()
        tourbox.assert_called_once()


class MacAppStoreFreeze(unittest.TestCase):
    def invoke(self, ids, *args):
        script = SCRIPT.parents[2] / "bin/topgrade-mas-verified"
        calls = []

        def mas(argv, **kwargs):
            calls.append(argv[1:])
            keys = ids if len(calls) == 1 else (argv[4:] if len(calls) == 2 else [])
            lines = [json.dumps(dict(adamID=int(key), version="1", newVersion="2")) for key in keys]
            return subprocess.CompletedProcess(argv, 0, "\n".join(lines), "")

        with patch.object(subprocess, "run", mas), patch.object(sys, "argv", [str(script), *args]):
            with contextlib.redirect_stdout(io.StringIO()), self.assertRaises(SystemExit) as exit_status:
                runpy.run_path(str(script), run_name="__main__")
        self.assertEqual(exit_status.exception.code, 0)
        return calls

    def test_frozen_id_never_reaches_accurate_lookup_or_empty_upgrade(self):
        fast = ["outdated", "--inaccurate", "--json"]
        self.assertEqual(self.invoke([1594607976]), [fast])
        lookup = ["outdated", "--accurate", "--json", "1594607977"]
        self.assertEqual(self.invoke([1594607976, 1594607977]),
                         [fast, lookup, ["upgrade", "--accurate", "1594607977"], lookup])

    def test_explicit_one_shot_opt_in(self):
        calls = self.invoke([1594607976], "--enable-krita-updates")
        self.assertEqual(calls[2], ["upgrade", "--accurate", "1594607976"])
        self.assertEqual(len(self.invoke([1594607976])), 1)
