"""Exercise autobump dispatch with synthetic repositories and fake Homebrew."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("autobump.sh")


class AutobumpTests(unittest.TestCase):
    def run_fixture(self, scenario):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            repo = root / "repo"
            repo.mkdir()
            (repo / "Formula").mkdir()
            for name in ("head-only", "stable-and-head"):
                (repo / "Formula" / f"{name}.rb").write_text("# Synthetic formula\n")
            fixture_env = {
                "PATH": os.environ["PATH"],
                "HOME": str(root),
                "LANG": "C",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_TERMINAL_PROMPT": "0",
            }
            git = lambda *args: subprocess.check_output(
                ["git", "-C", str(repo), *args], text=True, env=fixture_env,
            )
            git("init", "--quiet")
            git("add", "Formula")
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "Fixture")
            revision = git("rev-parse", "HEAD").strip()
            git("update-ref", "refs/remotes/origin/main", revision)
            git("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main")
            tools = root / "tools"
            tools.mkdir()
            brew = tools / "brew"
            brew.write_text(
                f"#!{sys.executable}\n" + """
import os
from pathlib import Path
import sys
mode = os.environ["SCENARIO"]
if sys.argv[1] == "ruby":
    if sys.argv[-1].endswith("/head-only.rb"):
        if mode == "metadata-error":
            raise SystemExit(1)
        print("unexpected" if mode == "metadata-invalid" else "head-only")
    else:
        print("stable")
elif sys.argv[1] == "bump":
    with open(os.environ["CALLS"], "a") as log:
        log.write(sys.argv[-1] + "\\n")
    if mode == "hidden-error":
        print("Latest livecheck version: error: fixture failure")
    elif mode == "bump-error":
        raise SystemExit(1)
    elif mode == "drift":
        Path("Formula/stable-and-head.rb").write_text("# Changed fixture\\n")
else:
    raise SystemExit("Unexpected Homebrew invocation")
""")
            brew.chmod(0o700)
            timeout = tools / "timeout"
            timeout.write_text('#!/bin/sh\nshift 2\nexec "$@"\n')
            timeout.chmod(0o700)
            summary, calls = root / "summary", root / "calls"
            env = fixture_env | {
                "PATH": str(tools) + os.pathsep + os.environ["PATH"],
                "TAP_NAME": "fixture/headfixes",
                "GITHUB_SHA": revision,
                "GITHUB_STEP_SUMMARY": str(summary),
                "CALLS": str(calls),
                "SCENARIO": scenario,
            }
            result = subprocess.run(["bash", str(SCRIPT)], cwd=repo, env=env, capture_output=True, text=True)
            self.assertEqual(calls.read_text().splitlines(), ["fixture/headfixes/stable-and-head"])
            return result.returncode, summary.read_text()

    def test_only_stable_formula_reaches_bump(self):
        code, summary = self.run_fixture("success")
        self.assertEqual(code, 0)
        self.assertIn("HEAD-only; stable release check not applicable", summary)
        self.assertIn("stable-and-head — completed", summary)

    def test_errors_remain_failures_and_later_stable_formula_is_checked(self):
        for scenario in ("metadata-error", "metadata-invalid", "hidden-error", "bump-error", "drift"):
            with self.subTest(scenario=scenario):
                code, _ = self.run_fixture(scenario)
                self.assertNotEqual(code, 0)


if __name__ == "__main__":
    unittest.main()
