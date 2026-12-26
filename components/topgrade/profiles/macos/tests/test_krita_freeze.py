"""Run the legacy entry point with state, downloads and app access replaced."""
import contextlib
import importlib.util
import io
from pathlib import Path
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
