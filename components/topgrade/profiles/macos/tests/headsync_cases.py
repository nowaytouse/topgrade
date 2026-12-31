#!/usr/bin/env python3.15
"""Exercise a HEAD-sync script using only synthetic formulae and fake commands."""

import fcntl
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

native = len(sys.argv) >= 3 and sys.argv[1] == "--native"
if native:
    command = [str(Path(sys.argv[2]).resolve(strict=True)), *sys.argv[3:]]
elif len(sys.argv) == 2:
    command = ["/bin/zsh", str(Path(sys.argv[1]).resolve(strict=True))]
else:
    raise SystemExit("usage: headsync_cases.py HEADSYNC_SCRIPT | --native EXECUTABLE [ARGS...]")
sha = "0123456789abcdef0123456789abcdef01234567"
ggml = '''class Ggml
  head "https://github.com/ggml-org/ggml.git", branch: "master"
  def install
    system "cmake", "-S", ".", "-B", "build", *args, *std_cmake_args
  end
end
'''
llama = '''class LlamaCpp
  head "https://github.com/ggml-org/llama.cpp.git", branch: "master"
  def fetch
    cd "tools/ui" do
      system "npm", "install", *std_npm_args(prefix: false)
    end
  end
end
'''
whisper = '''class WhisperCpp < Formula
  url "https://github.com/ggml-org/whisper.cpp/archive/refs/tags/v1.9.5.tar.gz"
  def install
    system "cmake", "-S", ".", "-B", "build", *args, *std_cmake_args
  end
end
'''

brew = r'''#!/usr/bin/python3
import os, pathlib, signal, subprocess, sys
args=sys.argv[1:]
root=pathlib.Path(os.environ["TEST_ROOT"])
def install_image(staged):
 keg = root/"Cellar/imagemagick"/("HEAD-" + staged[:7])
 keg.mkdir(exist_ok=True)
 source = {"tap":os.environ.get("TEST_RESULT_TAP", "homebrew/core"),"spec":"head",
           "scm_revision":os.environ.get("TEST_RESULT_REVISION",staged)}
 (keg/"INSTALL_RECEIPT.json").write_text(__import__("json").dumps({"source":source}))
 for link in (root/"opt/imagemagick", root/"var/homebrew/linked/imagemagick"):
  link.unlink()
  link.symlink_to(keg)
if args[:2] == ["ruby", "-e"] and args[2].endswith(("CachePrune.run(ARGV, apply: true)", "KegPrune.run(ARGV, apply: true)")):
 assert args[3] == "--" and os.environ["HOMEBREW_NO_INSTALL_CLEANUP"] == "1"
 assert not (root/"state/brew-headsync/ggml-llama-upgrade-active.json").exists()
 if "CachePrune.run" in args[2]:
  assert args[4:] == [str(root/"home/projects/fixture project")], args[4:]
 with (root/"events").open("a") as f: f.write("verified cleanup\n")
 sys.exit(0)
with (root/"events").open("a") as f: f.write("brew " + " ".join(args) + "\n")
if args == ["--repo", "homebrew/core"]:
 print(root/"core")
elif args == ["--repo"]:
 print(root/"brew-repo")
elif args == ["tap"]:
 print("homebrew/core\nexample/tools")
 if os.environ.get("TEST_CATALOG_REFRESH") == "1":
  print("example/clean\nexample/local")
elif args[:1] == ["--repo"] and args[1] in ("example/tools", "example/clean", "example/local"):
 print(root/{"example/tools":"tap", "example/clean":"clean-tap", "example/local":"local-tap"}[args[1]])
elif args == ["--prefix"]:
 print(root)
elif args == ["--cellar", "llvm"]:
 print(root/"Cellar/llvm")
elif args == ["update"]:
 if os.environ.get("HOMEBREW_NO_AUTO_UPDATE") != "1": print("auto-update guard missing",file=sys.stderr); sys.exit(30)
 if (root/"state/brew-headsync/active").exists(): print("journal was not recovered",file=sys.stderr); sys.exit(38)
 if os.environ.get("TEST_FAIL") == "update": print("injected brew update failure",file=sys.stderr); sys.exit(39)
 if os.environ.get("TEST_SWITCH_LLVM_PIN_AFTER_UPDATE") == "1":
  keg = root/"Cellar/llvm/23.1.4"; keg.mkdir(); pin = root/"var/homebrew/pinned/llvm"; pin.unlink(); pin.symlink_to(keg)
elif args == ["list", "--formula", "--pinned"]:
 if os.environ.get("TEST_FAIL_LIST") == "pinned": print("simulated pinned list error",file=sys.stderr); sys.exit(36)
 print(os.environ.get("TEST_PINNED", "llvm"))
elif args == ["list", "--formula", "--full-name"]:
 if os.environ.get("TEST_FAIL_LIST") == "installed": print("simulated installed list error",file=sys.stderr); sys.exit(37)
 print(os.environ.get("TEST_INSTALLED", "llvm\ntopgrade\nz3\natuin"))
elif args == ["studio-llvm-worker", "restore-z3-runtime", "llvm_stable"]:
 if os.environ.get("TEST_Z3_REPAIR_FAIL") and (root/"bulk-upgraded").exists(): sys.exit(52)
elif len(args) == 4 and args[:2] == ["studio-llvm-worker", "automatic"]:
 step = args[2]
 state = root/"state/brew-headsync"
 journal = pathlib.Path(args[3])
 assert journal == state/f"{step}-before.json" and not journal.exists()
 worker = pathlib.Path(os.environ["PATH"].split(os.pathsep,1)[0])
 assert worker.parent == state and (worker/"brew-studio-llvm-worker.rb").is_file()
 assert os.environ["HOMEBREW_NO_AUTO_UPDATE"] == "1"
 if step == "llvm_stable" and os.environ.get("TEST_CARGO_NEEDS_LIBGIT2"):
  if not (root/"bulk-upgraded").exists() or "libgit2" not in (root/"bulk-upgraded").read_text().splitlines():
   print("Homebrew Cargo cannot load llhttp through libgit2", file=sys.stderr); sys.exit(48)
 if step == "llvm_head":
  assert pathlib.Path(os.environ["HOMEBREW_CACHE"]).is_relative_to(root/"home")
  assert os.environ.get("HOMEBREW_NO_GITHUB_API") == "1"
  if mode := os.environ.get("TEST_LLVM_HEAD_FAIL"):
   if mode == "preflight":
    reason = worker/"failure.json"
    reason.write_text('"fetched commit differs from official main"'); reason.chmod(0o600)
    sys.exit(1)
   journal.write_text("{}"); journal.chmod(0o600)
   if mode == "recovered":
    done = journal.with_suffix(".json.done")
    done.write_text('{"restored":true,"error":"synthetic LLVM build failure"}'); done.chmod(0o600)
   print("synthetic LLVM preview interruption", file=sys.stderr); sys.exit(49)
 elif os.environ.get("TEST_LLVM_STABLE_FAIL") == "1":
  print("synthetic stable LLVM failure", file=sys.stderr); sys.exit(48)
 elif os.environ.get("TEST_LLVM_STABLE_UPGRADE") == "1":
  keg = root/"Cellar/llvm/23.1.6"
  keg.mkdir()
  (keg/"INSTALL_RECEIPT.json").write_text('{"source":{"spec":"stable"}}')
  for link in (root/"opt/llvm", root/"var/homebrew/pinned/llvm"):
   link.unlink(); link.symlink_to(keg)
  journal.write_text("{}"); journal.chmod(0o600)
  done = journal.with_suffix(".json.done")
  done.write_text(__import__("json").dumps({"verified":str(keg)})); done.chmod(0o600)
 else: assert step == "llvm_stable"
elif args[:3] == ["fetch", "--formula", "--HEAD"]:
 assert (root/"var/homebrew/pinned/llvm").is_symlink()
 if os.environ.get("TEST_HEAD_FETCH_FAIL"): sys.exit(45)
 (root/"prefetched-heads").write_text("\n".join(args[3:]))
elif args[:3] == ["fetch", "--formula", "--retry"]:
 assert (root/"var/homebrew/pinned/llvm").is_symlink()
 assert os.environ["HOMEBREW_DOWNLOAD_CONCURRENCY"] == "1"
 assert args[3:] and all(name in os.environ.get("TEST_INSTALLED", "").splitlines() for name in args[3:])
 assert all(not (root/"opt"/name.split("/")[-1]).resolve().name.startswith("HEAD-") for name in args[3:])
 if any(name.startswith("vendor/") for name in args[3:]) and os.environ.get("TEST_TAP_FETCH_FAIL"): sys.exit(46)
 if any("/" not in name or name.startswith("homebrew/core/") for name in args[3:]) and os.environ.get("TEST_CORE_FETCH_FAIL"): sys.exit(46)
elif args[:1] == ["upgrade"]:
 if os.environ.get("HOMEBREW_NO_INSTALL_CLEANUP") != "1":
  print("missing cleanup protection", file=sys.stderr); sys.exit(31)
 if os.environ.get("HOMEBREW_NO_AUTO_UPDATE") != "1": print("auto-update guard missing",file=sys.stderr); sys.exit(30)
 if "topgrade" in args: print("topgrade must not reach brew upgrade", file=sys.stderr); sys.exit(32)
 target = args[-1] if args[-1] in ("ggml", "llama.cpp") else "bulk"
 if target != "bulk" or not os.environ.get("TEST_HEADSYNC_NATIVE_CHILD"):
  for f in (root/"core/Formula/g/ggml.rb",root/"core/Formula/l/llama.cpp.rb"):
   if os.environ["TEST_SHA"] not in f.read_text(): print("formula revision mismatch",file=sys.stderr); sys.exit(33)
 if target == "bulk" and os.environ.get("TEST_REQUIRE_UNPIN_FOR_REMAINING") == "1":
  if (root/"var/homebrew/pinned/llvm").is_symlink():
   print("Pinned LLVM prevents remaining formula update", file=sys.stderr); sys.exit(44)
 if "--dry-run" in args:
  if os.environ.get("TEST_FAIL_PREFLIGHT") == "1":
   print("Pinned LLVM cannot satisfy llama.cpp",file=sys.stderr); sys.exit(44)
  if target == "bulk" and (dependency := os.environ.get("TEST_BULK_PLAN_DEPENDENCY")):
   print(f"==> Would upgrade dependency: {dependency} 1 -> 2")
  if (os.environ.get("TEST_PLAN_DRIFT") and args[-1:] == ["gh"]
      and (root/"bulk-upgraded").exists()):
   print("==> Would upgrade dependency: llvm 23.1.5 -> 23.1.6")
  if target == "bulk" and os.environ.get("TEST_LLVM_STABLE_UPGRADE") == "1":
   assert (root/"opt/llvm").resolve().name == "23.1.6"
  sys.exit(0)
 if os.environ.get("TEST_PAUSE_UPGRADE") == target:
  (root/"upgrade-paused").touch()
  for attempt in range(750):
   if (root/"upgrade-release").exists(): break
   __import__("time").sleep(.02)
 if os.environ.get("TEST_FAIL") == target: print("injected upgrade failure",file=sys.stderr); sys.exit(34)
 if target == "llama.cpp": (root/"pair-installed").touch()
 if target == "bulk" and os.environ.get("TEST_HEADSYNC_NATIVE_CHILD"):
  if os.environ.get("TEST_ZSH_RACE"):
   if {"zsh", "miniupnpc"}.intersection(args):
    assert len(args[3:]) == 1 and os.environ.get("HOMEBREW_MAKE_JOBS") == "1", "parallel install targets raced"
   else:
    assert os.environ.get("HOMEBREW_MAKE_JOBS") != "1", "unrelated formula was serialized"
  if args[-1] == "libgit2" and os.environ.get("TEST_CARGO_NEEDS_LIBGIT2"):
   assert os.environ.get("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK") == "1"
   assert (root/"var/homebrew/pinned/llvm").is_symlink()
  if staged := os.environ.get("TEST_STAGED_HEAD"):
   install_image(staged)
  still_outdated = set(os.environ.get("TEST_BULK_STILL_OUTDATED", "").splitlines())
  upgraded = [arg.rsplit("/", 1)[-1] for arg in args[1:] if not arg.startswith("--")]
  with (root/"bulk-upgraded").open("a") as tracked:
   tracked.writelines(name+"\n" for name in upgraded if name not in still_outdated)
  if loss := os.environ.get("TEST_LOST_ACTIVATION"):
   (root/loss).unlink()
   if os.environ.get("TEST_REPLACE_PUBLIC"): (root/loss).write_text("user-owned")
   if os.environ.get("TEST_EXIT_AFTER_LINK_LOSS"): sys.exit(34)
elif args[:1] == ["outdated"]:
 eligible={name.rsplit("/",1)[-1]:name for name in args[1:] if not name.startswith("--")}
 outdated=set(os.environ.get("TEST_OUTDATED", "topgrade").splitlines())
 if (root/"core-catalog-refreshed").exists(): outdated.add("postgresql@17")
 if (root/"jpeg-xl-committed").exists():
  outdated.difference_update(os.environ.get("TEST_JXL_REBUILDS", "").splitlines())
  if os.environ.get("TEST_JXL_STILL_OUTDATED") != "1": outdated.discard("jpeg-xl")
 upgraded = root/"bulk-upgraded"
 if upgraded.exists(): outdated.difference_update(upgraded.read_text().splitlines())
 found=[name for short,name in eligible.items() if short in outdated]
 mode=os.environ.get("TEST_OUTDATED_MODE", "normal")
 if mode == "malformed": print("{bad json"); sys.exit(1)
 if mode == "one-empty": print('{"formulae": [], "casks": []}'); sys.exit(1)
 if mode == "operational": print("simulated outdated transport failure",file=sys.stderr); sys.exit(2)
 if mode == "no-json": print("Error: synthetic formula syntax error",file=sys.stderr); sys.exit(1)
 if "--json=v2" in args:
  entries=[{"name":name,"pinned":mode == "newly-pinned"} for name in found]
  if entries and (staged := os.environ.get("TEST_STAGED_HEAD")):
   image = next(e for e in entries if e["name"] == "imagemagick")
   selected = upgraded.exists() or (root/"jpeg-xl-committed").exists()
   image.update(installed_versions=["HEAD-" + (staged[:7] if selected else "1111111")],
                current_version="HEAD-3333333" if selected else "HEAD-2222222")
  if mode == "unselected": entries=[{"name":"not-a-candidate","pinned":False}]
  if mode == "duplicate" and entries: entries.append(dict(entries[0]))
  print(__import__("json").dumps({"formulae":entries,"casks":[]}))
 else:
  print("\n".join(found))
 if found: sys.exit(1)
elif args[:1] == ["uses"]:
 if args[-1].split("/")[-1] == "jpeg-xl": print(os.environ.get("TEST_JXL_USERS", ""))
 elif args[-1] == "ggml": print(os.environ.get("TEST_GGML_USERS", ""))
 elif args[-1] == "llama.cpp": print(os.environ.get("TEST_LLAMA_USERS", ""))
 elif args[-1].split("/")[-1] == "protobuf": print(os.environ.get("TEST_PROTOBUF_USERS", ""))
 else: print("topgrade\natuin")
elif len(args) >= 4 and args[0] == "ruby" and args[2] in ("run", "recover", "repair", "pair-plan", "pair-repair", "pair-recover", "pair-upgrade", "pair-upgrade-recover", "protobuf-repair", "protobuf-recover"):
 state = (root/"state/brew-headsync").resolve()
 assert pathlib.Path(args[1]).parent == state and pathlib.Path(args[1]).is_file()
 assert pathlib.Path(args[3]) == state
 assert os.environ["HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK"] == "1"
 assert os.environ["HOMEBREW_NO_INSTALL_CLEANUP"] == "1"
 if args[2] == "pair-upgrade":
  assert args[4:] == [os.environ["TEST_SHA"]]
  pending = state/"ggml-llama-upgrade-active.json"
  with pending.open("x") as journal: journal.write("{}")
  caught = []
  def defer_signal(number, _frame):
   if not caught: caught.append(number)
  for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP): signal.signal(number, defer_signal)
  # This double checks Rust's subprocess contract; the real Ruby transaction's
  # exact selection, filesystem rollback and interrupted recovery have their own fixtures.
  try:
   for formula in ("ggml", "llama.cpp"):
    if caught: raise RuntimeError("provider transaction interrupted")
    result = subprocess.run([sys.executable, __file__, "upgrade", "--formula", "--fetch-HEAD", formula])
    if result.returncode: raise RuntimeError("provider builder failed")
    if caught: raise RuntimeError("provider transaction interrupted")
  except Exception as error:
   pending.unlink()
   print(str(error), file=sys.stderr)
   sys.exit(47)
  pending.unlink()
 elif args[2] == "pair-upgrade-recover":
  assert len(args) == 4
  (state/"ggml-llama-upgrade-active.json").unlink()
 elif args[2] == "protobuf-recover":
  assert len(args) == 4
  (state/"protobuf-active.json").unlink()
 elif args[2] == "protobuf-repair":
  assert args[4:] == ["protobuf", "owner/tap/opencv"], args
 elif args[2] == "recover":
  assert len(args) == 4
  if os.environ.get("TEST_JXL_LEAVE_PENDING") != "1":
   (state/"jpeg-xl-active.json").unlink(); print("original kegs restored")
 elif args[2] == "pair-recover":
  assert len(args) == 4
  assert not (state/"whisper-formula-active").exists(), "restore the formula before the keg journal"
  (state/"ggml-llama-active.json").unlink()
 elif args[2] in ("pair-plan", "pair-repair"):
  assert args[4:6] == ["ggml", "llama.cpp"]
  decision = os.environ.get("TEST_PAIR_PLAN", "repair")
  if args[2] == "pair-plan":
   assert not (state/"whisper-formula-active").exists()
   print(decision)
  elif decision == "whisper-compat":
   formula = root/"core/Formula/w/whisper.cpp.rb"
   assert "find_package(llama REQUIRED)" in formula.read_text()
   assert (state/"whisper-formula-active").is_dir()
  if args[2] == "pair-repair" and os.environ.get("TEST_PAIR_REPAIR_FAIL") == "1":
   (state/"ggml-llama-active.json").write_text("{}")
   sys.exit(46)
 elif args[2] == "repair":
  pass
 elif os.environ.get("TEST_JXL_FAIL") == "1":
  (state/"jpeg-xl-active.json").write_text("{}")
  print("synthetic ABI rebuild failure", file=sys.stderr); sys.exit(45)
 else:
  if staged := os.environ.get("TEST_STAGED_HEAD"):
   assert "imagemagick" in args[5:], args
   install_image(staged)
  (root/"jpeg-xl-committed").touch()
elif args == ["linkage", "--test"]:
 if os.environ.get("TEST_BATCH_BROKEN") == "1":
  print("Broken dependencies:\n  synthetic-jxl-library", file=sys.stderr)
elif args == ["linkage", "--test", "rust"]:
 if os.environ.get("TEST_RUST_HEALTH", "broken") == "broken":
  print("Broken dependencies: synthetic LLVM"); sys.exit(1)
elif args == ["--prefix", "rust"]:
 print(root/"rust-prefix")
elif args == ["list", "--versions", "ggml"]:
 print("ggml HEAD-"+os.environ["TEST_SHA"][:7]+(" HEAD-deadbee" if os.environ.get("TEST_EXTRA_HEAD") else ""))
elif args == ["list", "--versions", "llama.cpp"]:
 print("llama.cpp HEAD-"+os.environ["TEST_SHA"][:7]+(" HEAD-deadbee" if os.environ.get("TEST_EXTRA_HEAD") else ""))
elif len(args) == 2 and args[0] == "--prefix" and args[1] in ("ggml", "llama.cpp"):
 if os.environ.get("TEST_HEADSYNC_NATIVE_CHILD") and not (root/"pair-installed").exists():
  print(root/"previous-opt"/args[1])
 else:
  print(root/"opt"/args[1])
elif len(args) == 2 and args[0] == "--cellar" and args[1] in ("ggml", "llama.cpp"):
 print(root/"Cellar"/args[1])
elif args == ["missing"]:
 if missing := os.environ.get("TEST_MISSING"): print(missing)
else:
 print("unexpected brew call: " + repr(args),file=sys.stderr); sys.exit(35)
'''
git = r'''#!/usr/bin/python3
import os,pathlib,sys
args=sys.argv[1:]
root=pathlib.Path(os.environ["TEST_ROOT"])
with (root/"events").open("a") as f: f.write("git " + " ".join(args) + "\n")
if len(args)>=3 and args[0] == "-C" and pathlib.Path(args[1]).name == "tap" and os.environ.get("TEST_REAL_TAP") == "1":
 os.execv("/usr/bin/git", ["/usr/bin/git", *args])
if len(args)>=4 and args[0] == "-C" and args[2] == "status":
 if "--porcelain=v2" in args: print("# branch.ab +0 -0")
 if pathlib.Path(args[1]).resolve() == (root/"tap").resolve():
  state = os.environ.get("TEST_TAP_STATUS", "clean")
  if "brew update" in (root/"events").read_text().splitlines():
   state = os.environ.get("TEST_TAP_AFTER", state)
  if state == "dirty": print(" M Formula/example.rb")
  if state == "unmerged": print("u UU Formula/example.rb" if "--porcelain=v2" in args else "UU Formula/example.rb")
  sys.exit(0)
 state=os.environ.get("TEST_GIT_STATUS", "clean")
 if state == "fail": print("simulated git error",file=sys.stderr); sys.exit(41)
 if state == "dirty": print(" M Formula/g/ggml.rb")
elif len(args)>=3 and args[0] == "-C" and os.environ.get("TEST_CATALOG_REFRESH") == "1":
 repo = pathlib.Path(args[1]).name
 assert repo in ("core", "brew-repo", "clean-tap", "local-tap"), args
 if args[2:] == ["branch", "--show-current"]:
  print("main")
 elif args[2:] == ["for-each-ref", "--format=%(upstream)%09%(upstream:remotename)%09%(upstream:remoteref)", "refs/heads/main"]:
  print("refs/remotes/origin/main\torigin\trefs/heads/main" if repo != "local-tap" else "\t\t")
 elif args[2:] == ["remote"] and repo == "local-tap":
  print("origin")
 elif args[2:] == ["remote", "get-url", "origin"] and repo == "local-tap":
  print("." if os.environ.get("TEST_SELF_REMOTE") == "1" else "https://example.invalid/tap")
 elif args[2:] == ["rev-parse", "--verify", "HEAD"]:
  print("b"*40 if (root/f"{repo}-catalog-refreshed").exists() else "a"*40)
 elif args[2:] == ["rev-parse", "--verify", "refs/remotes/origin/main"]:
  print("b"*40)
 elif args[2:4] == ["merge-base", "--is-ancestor"]:
  assert args[4:] in (["b"*40, "a"*40], ["a"*40, "b"*40]), args
  sys.exit(1 if args[4] == "b"*40 else 0)
 elif args[2:] == ["fetch", "--no-tags", "--no-recurse-submodules", "--no-write-fetch-head", "--", "origin", "refs/heads/main:refs/remotes/origin/main"]:
  assert repo in ("core", "brew-repo", "clean-tap"), args
  assert not (root/"state/brew-headsync/active").exists(), "catalog refresh before journal recovery"
  if os.environ.get("TEST_FAIL") == "fetch-" + repo:
   print("injected catalog fetch failure", file=sys.stderr); sys.exit(46)
  (root/f"{repo}-catalog-fetched").touch()
 elif args[2:] == ["merge", "--ff-only", "--no-autostash", "--no-squash", "--no-overwrite-ignore", "--", "b"*40]:
  assert repo in ("core", "brew-repo", "clean-tap") and (root/f"{repo}-catalog-fetched").exists(), args
  if os.environ.get("TEST_FAIL") == "merge-" + repo:
   print("injected catalog merge failure", file=sys.stderr); sys.exit(46)
  (root/f"{repo}-catalog-refreshed").touch()
 else:
  print("unexpected catalog Git call: " + repr(args), file=sys.stderr); sys.exit(42)
elif args[:1] == ["ls-remote"]:
 with (root/"events").open("a") as f:
  f.write("gitconfig count=" + os.environ.get("GIT_CONFIG_COUNT", "") + " key0=" + os.environ.get("GIT_CONFIG_KEY_0", "") + " value0=" + os.environ.get("GIT_CONFIG_VALUE_0", "") + " key1=" + os.environ.get("GIT_CONFIG_KEY_1", "") + " value1=" + os.environ.get("GIT_CONFIG_VALUE_1", "") + "\n")
 print(os.environ["TEST_SHA"]+"\trefs/heads/master")
else:
 print("unexpected git call: "+repr(args),file=sys.stderr); sys.exit(42)
'''
helper = r'''#!/bin/sh
printf '%s\n' 'unexpected engine update' >> "$TEST_ROOT/events"
exit 43
'''


class Fixture:
    def __init__(self, root):
        self.root = root
        self.core = root / "core"
        self.state = root / "state/brew-headsync"
        self.home = root / "home"
        (self.home / "projects/fixture project/.git").mkdir(parents=True)
        (self.home / ".config").mkdir()
        (self.home / ".config/project-deps.json").write_text('{"roots":["~/projects"]}')
        self.bin = root / "bin"
        for directory in (self.core / "Formula/g", self.core / "Formula/l", self.state,
                          self.home / ".local/bin", self.bin, root / "opt", root / "rust-prefix/bin",
                          root / "Cellar/llvm/23.1.5", root / "var/homebrew/pinned", root / "var/homebrew/linked",
                          root / "Cellar/ggml" / ("HEAD-" + sha[:7]) / "include",
                          root / "Cellar/llama.cpp" / ("HEAD-" + sha[:7]) / "bin"):
            directory.mkdir(parents=True, exist_ok=True)
        (root / "Cellar/llvm/23.1.5/INSTALL_RECEIPT.json").write_text(json.dumps({"source": {"spec": "stable"}}))
        (root / "opt/llvm").symlink_to(root / "Cellar/llvm/23.1.5")
        (root / "var/homebrew/pinned/llvm").symlink_to(root / "Cellar/llvm/23.1.5")
        (root / "var/homebrew/locks").mkdir()
        self.original = {self.core / "Formula/g/ggml.rb": ggml,
                         self.core / "Formula/l/llama.cpp.rb": llama}
        for path, content in self.original.items():
            path.write_text(content)
        for name in ("ggml", "llama.cpp"):
            (root / "opt" / name).symlink_to(root / "Cellar" / name / ("HEAD-" + sha[:7]))
            (root / "var/homebrew/linked" / name).symlink_to(root / "Cellar" / name / ("HEAD-" + sha[:7]))
            (root / "opt" / name / "INSTALL_RECEIPT.json").write_text(
                json.dumps({"source": {"spec": "head", "scm_revision": sha}})
            )
        (root / "opt/ggml/include/ggml-backend.h").write_text("ggml_backend_sched_set_copy_callback\n")
        (root / "opt/llama.cpp/bin/llama-cli").write_text("#!/bin/sh\necho llama-synthetic\n")
        (root / "opt/llama.cpp/bin/llama-cli").chmod(0o755)
        (root / "rust-prefix/bin/rustc").write_text("#!/bin/sh\necho rustc-fixture\n")
        (root / "rust-prefix/bin/rustc").chmod(0o755)
        for path, content in ((self.bin / "brew", brew), (self.bin / "git", git),
                              (self.bin / "nm", "#!/bin/sh\necho ggml_backend_sched_set_copy_callback\n"),
                              (self.home / ".local/bin/topgrade-rustup-headsync", helper)):
            if content.startswith("#!/usr/bin/python3"):
                content = content.replace("#!/usr/bin/python3", f"#!{sys.executable}", 1)
            path.write_text(content)
            path.chmod(0o755)
        (self.bin / "llama-cli").symlink_to(root / "opt/llama.cpp/bin/llama-cli")
        if ruby := os.environ.get("TOPGRADE_FIXTURE_RUBY"):
            (self.bin / "ruby").symlink_to(Path(ruby).resolve(strict=True))
        (self.bin / "python3").symlink_to(sys.executable)
        (self.bin / "python3.15").symlink_to(sys.executable)
        self.env = {"PATH": f"{self.bin}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(self.home),
                    "XDG_STATE_HOME": str(root / "state"), "TEST_ROOT": str(root), "TEST_SHA": sha,
                    "TMPDIR": str(root), "LC_ALL": "C",
                    "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "core.pager",
                    "GIT_CONFIG_VALUE_0": "fixture-pager",
                    "TEST_PINNED": "llvm",
                    "TEST_INSTALLED": "llvm\ntopgrade\nz3\natuin"}

    def run(self, **overrides):
        for marker in ("bulk-upgraded", "jpeg-xl-committed"):
            (self.root / marker).unlink(missing_ok=True)
        env = self.env | overrides
        if native:
            env["TEST_HEADSYNC_NATIVE_CHILD"] = "1"
        result = subprocess.run(command, env=env, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=30)
        assert "unexpected engine update" not in self.events(), result.stdout
        return result

    def events(self):
        path = self.root / "events"
        return path.read_text().splitlines() if path.exists() else []

    def assert_restored(self):
        for path, content in self.original.items():
            assert path.read_text() == content, path
        assert not (self.state / "active").exists()

    def journal(self, foreign=False, incomplete=False):
        journal = self.state / "active"
        for part in ("original", "patched"):
            (journal / part).mkdir(parents=True)
        for path, content in self.original.items():
            (journal / "original" / path.name).write_text(content)
            (journal / "patched" / path.name).write_text("patched " + path.name + "\n")
        first, second = self.original
        first.write_text("patched " + first.name + "\n")
        if foreign:
            second.write_text("foreign edit\n")
        if incomplete:
            (journal / "patched" / second.name).unlink()


def case(name, callback):
    with tempfile.TemporaryDirectory(prefix="headsync-regression-") as directory:
        fixture = Fixture(Path(directory).resolve())
        try:
            callback(fixture)
        except Exception as error:
            print(f"FAIL {name}: {error}")
            return False
    print(f"PASS {name}")
    return True


def clean_guard(f, status):
    result = f.run(TEST_GIT_STATUS=status)
    assert result.returncode != 0, result.stdout
    expected = "homebrew/core is dirty" if status == "dirty" else "cannot inspect homebrew/core status"
    assert expected in result.stdout, result.stdout
    assert "brew update" not in f.events(), f.events()
    f.assert_restored()


def recover(f):
    f.journal()
    result = f.run(TEST_FAIL="update")
    assert result.returncode != 0 and "injected brew update failure" in result.stdout, result.stdout
    f.assert_restored()
    assert "brew update" in f.events(), f.events()


def refusal(f, kind):
    f.journal(foreign=kind == "foreign", incomplete=kind == "incomplete")
    before = {p: p.read_text() for p in f.original}
    result = f.run()
    assert result.returncode != 0, result.stdout
    assert (f.state / "active").is_dir()
    assert all(p.read_text() == contents for p, contents in before.items())
    assert "brew update" not in f.events()


def upgrade_failure(f, name):
    kwargs = {"TEST_FAIL": name}
    if name == "bulk":
        kwargs["TEST_OUTDATED"] = "topgrade\nz3"
    result = f.run(**kwargs)
    assert result.returncode != 0 and "injected upgrade failure" in result.stdout, result.stdout
    f.assert_restored()
    result = f.run()
    assert result.returncode == 0, result.stdout
    f.assert_restored()


def idempotent(f):
    for _ in range(2):
        result = f.run(TEST_OUTDATED="topgrade\nz3")
        assert result.returncode == 0, result.stdout
        assert "HEAD sync transaction: OK" in result.stdout
        f.assert_restored()
    upgrades = [line for line in f.events() if line.startswith("brew upgrade") and "--dry-run" not in line]
    assert len(upgrades) == (4 if native else 6) and all("topgrade" not in line for line in upgrades), upgrades


def dirty_tap_preserves_checkout(f, mode, failed_refresh="", self_remote=False):
    (f.root / "pair-installed").touch()
    tap = f.root / "tap"
    upstream = f.root / "upstream"
    for path in (upstream, f.root / "brew-repo", f.root / "clean-tap", f.root / "local-tap"):
        path.mkdir()
    git_env = f.env | {
        "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.test",
        "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "fixture@example.test",
    }

    def run_git(path, *args):
        return subprocess.check_output(
            ["/usr/bin/git", "-C", str(path), *args], env=git_env, stderr=subprocess.DEVNULL,
        ).strip()

    run_git(upstream, "init", "-b", "main")
    local_paths = ("staged.rb", "unstaged.rb", "untracked.rb", "ignored.rb")
    staged, unstaged, untracked, ignored = local_paths
    (upstream / ".gitignore").write_text("ignored.rb\n")
    for name in (staged, unstaged, "safe.rb"):
        (upstream / name).write_text("base\n")
    run_git(upstream, "add", "--", ".gitignore", staged, unstaged, "safe.rb")
    run_git(upstream, "commit", "-m", "base")
    run_git(f.root, "clone", str(upstream), str(tap))
    original = run_git(tap, "rev-parse", "HEAD")
    (tap / staged).write_text("preserve index and bytes\n")
    run_git(tap, "add", "--", staged)
    for name in (unstaged, untracked, ignored):
        (tap / name).write_text(f"preserve {name}\n")
    if mode in ("fast-forward", "diverged"):
        (upstream / "safe.rb").write_text("catalog refresh\n")
        run_git(upstream, "commit", "-am", "update catalog")
    elif mode == "overlap":
        # Git's fast-forward could absorb an identical staged change.
        (upstream / staged).write_bytes((tap / staged).read_bytes())
        run_git(upstream, "commit", "-am", "update staged path")
    elif mode == "ignored-overlap":
        (upstream / ignored).write_text("tracked upstream\n")
        run_git(upstream, "add", "-f", "--", ignored)
        run_git(upstream, "commit", "-m", "track ignored file")
    if mode == "ahead":
        run_git(tap, "add", "--", staged, unstaged, untracked)
        run_git(tap, "commit", "-m", "locally maintained tap")
    if mode == "diverged":
        (tap / "fork.rb").write_text("fork-only committed file\n")
        run_git(tap, "add", "--", "fork.rb")
        run_git(tap, "commit", "--only", "-m", "fork commit", "--", "fork.rb")
    start = run_git(tap, "rev-parse", "HEAD")
    before = run_git(tap, "status", "--porcelain=v1", "--untracked-files=all")
    staged_before = run_git(tap, "diff", "--cached", "--binary")
    originals = {name: (tap / name).read_bytes() for name in local_paths}
    target = run_git(upstream, "rev-parse", "HEAD")

    result = f.run(TEST_REAL_TAP="1", TEST_CATALOG_REFRESH="1",
                   TEST_INSTALLED="llvm\npostgresql@17", TEST_FAIL=failed_refresh,
                   TEST_SELF_REMOTE=str(int(self_remote)))
    events = f.events()
    assert "brew update" not in events, events
    assert run_git(tap, "status", "--porcelain=v1", "--untracked-files=all") == before
    assert run_git(tap, "diff", "--cached", "--binary") == staged_before
    assert {name: (tap / name).read_bytes() for name in local_paths} == originals
    core_refreshed = failed_refresh != "fetch-core"
    if core_refreshed:
        assert run_git(tap, "rev-parse", "refs/remotes/origin/main") == target
    if mode == "fast-forward" and core_refreshed:
        assert run_git(tap, "rev-parse", "HEAD") == target
        assert (tap / "safe.rb").read_text() == "catalog refresh\n"
        assert "Updated example/tools:" in result.stdout, result.stdout
    else:
        assert run_git(tap, "rev-parse", "HEAD") == start
    assert not (tap / ".git/MERGE_HEAD").exists()
    assert not (tap / ".git/refs/stash").exists()

    if failed_refresh:
        diagnostic = f"injected catalog {failed_refresh.split('-', 1)[0]} failure"
        assert result.returncode != 0 and diagnostic in result.stdout, result.stdout
    elif mode == "ignored-overlap":
        assert result.returncode != 0 and "would be overwritten by merge" in result.stdout, result.stdout
    else:
        tap_deferred = mode in ("overlap", "diverged")
        expected_deferred = tap_deferred or not self_remote
        assert (result.returncode != 0) == expected_deferred, result.stdout
        deferred = next((line for line in result.stdout.splitlines()
                         if "Homebrew catalog refresh deferred for:" in line), "")
        assert ("example/tools" in deferred) == tap_deferred, deferred
        assert ("example/local" in deferred) != self_remote, deferred
        assert "example/clean" not in deferred, deferred
        if mode == "current":
            assert "Current example/tools:" in result.stdout and start == original, result.stdout
        if self_remote:
            assert "Preserving example/local: local-only catalog" in result.stdout, result.stdout

    upgrades = [line for line in events if line.startswith("brew upgrade ") and "--dry-run" not in line]
    if not core_refreshed:
        assert not upgrades and not (f.root / "core-catalog-refreshed").exists(), events
        assert not any(line.startswith(f"git -C {tap} fetch ") for line in events), events
    else:
        assert "already installed at the full target revision" in result.stdout, result.stdout
        assert upgrades == ["brew upgrade --formula --fetch-HEAD postgresql@17"], events
        assert (f.root / "core-catalog-refreshed").exists()
        assert (f.root / "brew-repo-catalog-refreshed").exists() == (failed_refresh != "fetch-brew-repo")
        assert (f.root / "clean-tap-catalog-refreshed").exists() == (failed_refresh != "merge-clean-tap")
        [initial, verified] = [i for i, line in enumerate(events)
                               if line == "brew outdated --formula --fetch-HEAD --json=v2 postgresql@17"]
        refreshes = [i for i, line in enumerate(events) if line.startswith("git -C ") and
                     (" fetch " in line or " merge " in line)]
        assert refreshes[-1] < initial < events.index(upgrades[0]) < verified, events
    f.assert_restored()


def tap_conflict_stops_before_pair(f, after_update):
    result = f.run(**{"TEST_TAP_AFTER" if after_update else "TEST_TAP_STATUS": "unmerged"})
    assert result.returncode != 0 and "example/tools has unresolved Git conflicts" in result.stdout, result.stdout
    assert ("brew update" in f.events()) == after_update, f.events()
    assert not any(line.startswith("brew upgrade ") for line in f.events()), f.events()
    f.assert_restored()


def outdated_exit_one_without_json_explains_error(f):
    result = f.run(TEST_OUTDATED_MODE="no-json")
    assert result.returncode != 0 and "no formula inventory" in result.stdout, result.stdout
    assert "synthetic formula syntax error" in result.stdout, result.stdout
    f.assert_restored()


def jpeg_xl_abi_transaction(f, users, fail=False):
    target = "nyamiiko/headfixes/jpeg-xl"
    consumer = "homebrew-ffmpeg/ffmpeg/ffmpeg"
    result = f.run(TEST_INSTALLED=f"llvm\n{target}\n{consumer}\nz3", TEST_OUTDATED="jpeg-xl\nffmpeg\nz3",
                   TEST_JXL_USERS=users, TEST_JXL_FAIL=str(int(fail)),
                   TEST_JXL_REBUILDS="ffmpeg" if consumer in users.splitlines() else "")
    events = f.events()
    [transaction] = [line for line in events if line.startswith("brew ruby ") and " run " in line]
    assert transaction.split(" run ", 1)[1].split()[1:] == [target, *users.splitlines()], events
    upgrades = [line for line in events if line.startswith("brew upgrade ")]
    assert all(target not in line for line in upgrades), events
    bulk = [line for line in upgrades if line.endswith(" z3") and "--dry-run" not in line]
    if fail:
        assert result.returncode != 0 and "original kegs restored" in result.stdout, result.stdout
        assert not bulk, events
        assert not (f.state / "jpeg-xl-active.json").exists()
        [recovery] = [line for line in events if line.startswith("brew ruby ") and " recover " in line]
        assert events.index(transaction) < events.index(recovery), events
    else:
        assert result.returncode == 0 and len(bulk) == 1, (result.stdout, events)
        assert events.index(transaction) < events.index(bulk[0]), events
        assert (consumer not in bulk[0]) == (consumer in users.splitlines()), events
        [before, after] = [i for i, line in enumerate(events)
                           if line.startswith("brew ruby ") and " repair " in line]
        assert before < events.index(transaction) < events.index(bulk[0]) < after, events
    f.assert_restored()


def jpeg_xl_repairs_current_provider(f):
    (f.root / "pair-installed").touch()
    target = "nyamiiko/headfixes/jpeg-xl"
    result = f.run(TEST_INSTALLED=f"llvm\n{target}\nvips", TEST_JXL_USERS="vips")
    assert result.returncode == 0 and "No remaining outdated formulae" in result.stdout, result.stdout
    events = f.events()
    [repair] = [line for line in events if line.startswith("brew ruby ") and " repair " in line]
    assert repair.split(" repair ", 1)[1].split()[1:] == [target, "vips"], events
    assert not any(line.startswith("brew upgrade ") or " run " in line for line in events), events
    f.assert_restored()


def jpeg_xl_recovers_before_brew_refresh(f, leave_pending=False):
    f.state.mkdir(parents=True, exist_ok=True)
    pending = f.state / "jpeg-xl-active.json"
    pending.write_text("{}")
    result = f.run(TEST_JXL_LEAVE_PENDING=str(int(leave_pending)))
    assert f.events()[0].startswith("brew ruby ") and " recover " in f.events()[0], f.events()
    if leave_pending:
        assert result.returncode != 0 and "left a pending journal" in result.stdout, result.stdout
        assert pending.exists() and "brew update" not in f.events(), f.events()
    else:
        assert result.returncode == 0 and not pending.exists(), result.stdout
    f.assert_restored()


def broken_post_upgrade_linkage_fails(f, outdated="z3"):
    (f.root / "pair-installed").touch()
    result = f.run(TEST_OUTDATED=outdated, TEST_BATCH_BROKEN="1")
    assert result.returncode != 0 and "Linkage check at the end of Homebrew maintenance" in result.stdout, result.stdout
    assert "synthetic-jxl-library" in result.stdout and "HEAD sync transaction: OK" not in result.stdout, result.stdout
    f.assert_restored()


def rolling_z3_abi_boundary(f, fail=False):
    z3 = f.root / "Cellar/z3/HEAD-1234567"
    z3.mkdir(parents=True)
    (f.root / "opt/z3").symlink_to(z3)
    result = f.run(TEST_OUTDATED="z3\natuin", TEST_RUST_HEALTH="healthy", TEST_Z3_REPAIR_FAIL="1" if fail else "")
    events = f.events()
    checks = [i for i, event in enumerate(events) if "restore-z3-runtime" in event]
    stable = next(i for i, event in enumerate(events) if "automatic llvm_stable" in event)
    upgrade = events.index("brew upgrade --formula --fetch-HEAD z3")
    assert len(checks) == 2 and checks[0] < stable < upgrade < checks[1], events
    other = "brew upgrade --formula --fetch-HEAD atuin"
    if fail:
        assert result.returncode != 0 and other not in events, result.stdout
    else:
        assert result.returncode == 0 and checks[1] < events.index(other), result.stdout
    assert (f.root / "var/homebrew/pinned/llvm").resolve() == (f.root / "opt/llvm").resolve()
    f.assert_restored()


def protobuf_repair_order(f, failed=False):
    f.state.mkdir(parents=True, exist_ok=True)
    (f.state / "protobuf-active.json").write_text("{}")
    result = f.run(TEST_INSTALLED="llvm\nprotobuf\nowner/tap/opencv",
                   TEST_PROTOBUF_USERS="owner/tap/opencv", TEST_OUTDATED="protobuf",
                   TEST_FAIL="bulk" if failed else "")
    events = f.events()
    assert " protobuf-recover " in events[0], events
    assert not (f.state / "protobuf-active.json").exists(), events
    [before, after] = [i for i, event in enumerate(events) if " protobuf-repair " in event]
    upgrade = events.index("brew upgrade --formula --fetch-HEAD protobuf")
    assert before < upgrade < after, events
    assert (result.returncode != 0) == failed, result.stdout
    if failed:
        assert "injected upgrade failure" in result.stdout, result.stdout
    else:
        assert after < events.index("brew linkage --test"), events
    f.assert_restored()


def pair_consumer_repair_order(f):
    f.state.mkdir(parents=True, exist_ok=True)
    (f.state / "ggml-llama-active.json").write_text("{}")
    result = f.run(TEST_GGML_USERS="llama.cpp\nwhisper.cpp",
                   TEST_LLAMA_USERS="homebrew-ffmpeg/ffmpeg/ffmpeg\nwhisper.cpp",
                   TEST_OUTDATED="z3")
    assert result.returncode == 0, result.stdout
    events = f.events()
    assert " pair-recover " in events[0] and not (f.state / "ggml-llama-active.json").exists(), events
    [first, second] = [i for i, line in enumerate(events) if " pair-repair " in line]
    [first_plan, second_plan] = [i for i, line in enumerate(events) if " pair-plan " in line]
    pair_upgrade = events.index("brew upgrade --formula --fetch-HEAD llama.cpp")
    bulk_upgrade = events.index("brew upgrade --formula --fetch-HEAD z3")
    linkage = events.index("brew linkage --test")
    assert pair_upgrade < first_plan < first < bulk_upgrade < second_plan < second < linkage, events
    expected = ["ggml", "llama.cpp", "homebrew-ffmpeg/ffmpeg/ffmpeg", "whisper.cpp"]
    assert events[first].split(" pair-repair ", 1)[1].split()[1:] == expected, events
    assert events[second].split(" pair-repair ", 1)[1].split()[1:] == expected, events
    f.assert_restored()


def pair_consumer_repair_failure_recovers(f):
    result = f.run(TEST_LLAMA_USERS="whisper.cpp", TEST_OUTDATED="z3", TEST_PAIR_REPAIR_FAIL="1")
    assert result.returncode != 0 and "ggml/llama.cpp consumer linkage repair failed" in result.stdout, result.stdout
    events = f.events()
    assert any(" pair-recover " in line for line in events), events
    assert "brew upgrade --formula --fetch-HEAD z3" not in events, events
    assert not (f.state / "ggml-llama-active.json").exists()
    f.assert_restored()


def whisper_compat_overlay_is_restored(f):
    (f.root / "pair-installed").touch()
    path = f.core / "Formula/w/whisper.cpp.rb"
    path.parent.mkdir()
    path.write_text(whisper)
    original = path.stat()
    result = f.run(TEST_GGML_USERS="whisper.cpp", TEST_PAIR_PLAN="whisper-compat", TEST_OUTDATED="")
    assert result.returncode == 0, result.stdout
    assert any(" pair-repair " in line for line in f.events()), f.events()
    assert path.read_text() == whisper
    restored = path.stat()
    assert (original.st_mode, original.st_mtime_ns) == (restored.st_mode, restored.st_mtime_ns)
    assert not (f.state / "whisper-formula-active").exists()
    f.assert_restored()


def whisper_overlay_recovers_before_pair_kegs(f):
    path = f.core / "Formula/w/whisper.cpp.rb"
    path.parent.mkdir()
    journal = f.state / "whisper-formula-active"
    patched = whisper.replace("def install", "def install\n    # synthetic overlay")
    for folder, content in (("original", whisper), ("patched", patched)):
        (journal / folder).mkdir(parents=True)
        (journal / folder / path.name).write_text(content)
    path.write_text(patched)
    (f.state / "ggml-llama-active.json").write_text("{}")
    result = f.run(TEST_PAIR_PLAN="current", TEST_FAIL="update")
    assert result.returncode != 0 and "injected brew update failure" in result.stdout, result.stdout
    assert any(" pair-recover " in line for line in f.events()), f.events()
    assert path.read_text() == whisper
    assert not journal.exists() and not (f.state / "ggml-llama-active.json").exists()
    f.assert_restored()


def rust_guard(f):
    result = f.run(TEST_OUTDATED="topgrade\natuin")
    assert result.returncode != 0 and "depends on Homebrew Rust" in result.stdout, (result.stdout, f.events())
    f.assert_restored()
    assert not any(line.startswith("brew upgrade") and "atuin" in line for line in f.events())


def rust_healthy(f):
    result = f.run(TEST_OUTDATED="topgrade\natuin", TEST_RUST_HEALTH="healthy")
    assert result.returncode == 0, result.stdout
    assert any(line.startswith("brew upgrade") and line.endswith("atuin") for line in f.events())
    f.assert_restored()


def stale_head_is_not_active(f):
    result = f.run(TEST_EXTRA_HEAD="1")
    assert result.returncode == 0, result.stdout
    f.assert_restored()


def wrong_active_head(f):
    old = f.root / "Cellar/llama.cpp/HEAD-deadbee"
    old.mkdir()
    link = f.root / "opt/llama.cpp"
    link.unlink()
    link.symlink_to(old)
    result = f.run()
    assert result.returncode != 0 and "llama.cpp did not land" in result.stdout, result.stdout
    f.assert_restored()


def dangling_pending(f):
    pending = f.core / "Formula/g/ggml.rb.headsync-pending"
    pending.symlink_to(f.root / "outside-missing")
    result = f.run()
    assert result.returncode != 0 and "unexpected pending file" in result.stdout, result.stdout
    assert pending.is_symlink() and not (f.root / "outside-missing").exists()
    f.assert_restored()


def different_full_revision(f):
    receipt = f.root / "opt/llama.cpp/INSTALL_RECEIPT.json"
    receipt.write_text(json.dumps({"source": {"spec": "head", "scm_revision": sha[:7] + "f" * 33}}))
    result = f.run()
    assert result.returncode != 0 and "full revision" in result.stdout, result.stdout
    f.assert_restored()


def mismatched_pair_stops_remaining(f):
    different_full_revision(f)
    events = f.events()
    assert "brew upgrade --formula --fetch-HEAD llama.cpp" in events, events
    assert not any(line.startswith("brew outdated ") for line in events), events


def blocked_pair_does_not_upgrade(f):
    result = f.run(TEST_FAIL_PREFLIGHT="1")
    assert result.returncode != 0 and "preflight failed before either keg was upgraded" in result.stdout, result.stdout
    upgrades = [line for line in f.events() if line.startswith("brew upgrade ")]
    assert upgrades == ["brew upgrade --dry-run --formula --fetch-HEAD ggml llama.cpp"], upgrades
    f.assert_restored()


def pin_scan_exclusions(f):
    versioned = "\nllvm@22" if native else ""
    result = f.run(TEST_INSTALLED=f"llvm\nnyamiiko/tools/llvm-head\ntopgrade\nz3\natuin{versioned}",
                   TEST_OUTDATED="topgrade\nz3")
    assert result.returncode == 0, result.stdout
    scan = next(line for line in f.events() if line.startswith("brew outdated "))
    assert "llvm" not in scan and "topgrade" not in scan, scan
    assert "z3" in scan, scan
    f.assert_restored()


def unrelated_pin_excluded(f):
    result = f.run(TEST_OUTDATED="z3\natuin",
                   TEST_PINNED="llvm\nz3",
                   TEST_RUST_HEALTH="healthy")
    assert result.returncode == 0, result.stdout
    scan = next(line for line in f.events() if line.startswith("brew outdated "))
    assert "z3" not in scan and "atuin" in scan, scan
    bulk = [line for line in f.events() if line == "brew upgrade --formula --fetch-HEAD atuin"]
    assert bulk, f.events()
    f.assert_restored()


def outdated_exit_one_nonempty_is_parsed(f):
    result = f.run(TEST_OUTDATED="atuin", TEST_RUST_HEALTH="healthy")
    assert result.returncode == 0, result.stdout
    scan = next(line for line in f.events() if line.startswith("brew outdated "))
    assert "--json=v2" in scan, scan
    assert "brew upgrade --formula --fetch-HEAD atuin" in f.events(), f.events()
    f.assert_restored()


def remaining_llvm_pin_is_suspended_for_upgrades(f):
    # A real Homebrew build may reject a pinned LLVM dependency even when the
    # current stable LLVM keg is installed alongside a HEAD LLVM keg.
    result = f.run(TEST_OUTDATED="z3", TEST_REQUIRE_UNPIN_FOR_REMAINING="1")
    assert result.returncode == 0, result.stdout
    events = f.events()
    preview = "brew upgrade --dry-run --formula --fetch-HEAD z3"
    actual = "brew upgrade --formula --fetch-HEAD z3"
    assert events.index(preview) < events.index(actual), events
    pin = f.root / "var/homebrew/pinned/llvm"
    assert pin.is_symlink() and pin.resolve() == (f.root / "opt/llvm").resolve(), events
    assert not pin.with_name(".llvm.topgrade-headsync-suspended").exists(), events
    f.assert_restored()


def remaining_upgrade_failure_restores_exact_llvm_pin(f):
    result = f.run(TEST_INSTALLED="llvm\nz3\njpeg-xl\nvips", TEST_JXL_USERS="vips",
                   TEST_OUTDATED="z3", TEST_REQUIRE_UNPIN_FOR_REMAINING="1", TEST_FAIL="bulk")
    events = f.events()
    bulk = events.index("brew upgrade --formula --fetch-HEAD z3")
    assert any(" repair " in event and event.endswith("jpeg-xl vips") for event in events[bulk + 1:]), events
    assert result.returncode != 0 and "injected upgrade failure" in result.stdout, result.stdout
    pin = f.root / "var/homebrew/pinned/llvm"
    assert pin.is_symlink() and pin.resolve() == (f.root / "opt/llvm").resolve(), f.events()
    assert not pin.with_name(".llvm.topgrade-headsync-suspended").exists(), f.events()
    f.assert_restored()


def remaining_llvm_dependency_plan_fails_closed(f, dependency="llvm"):
    result = f.run(TEST_OUTDATED="z3", TEST_BULK_PLAN_DEPENDENCY=dependency)
    assert result.returncode != 0 and f"would modify protected formula {dependency}" in result.stdout, result.stdout
    events = f.events()
    assert "brew upgrade --dry-run --formula --fetch-HEAD z3" in events, events
    assert "brew upgrade --formula --fetch-HEAD z3" not in events, events
    pin = f.root / "var/homebrew/pinned/llvm"
    assert pin.is_symlink() and pin.resolve() == (f.root / "opt/llvm").resolve(), events
    assert not pin.with_name(".llvm.topgrade-headsync-suspended").exists(), events
    f.assert_restored()


def llvm_channels_run_in_order(f):
    lock_dir = f.root / "var/homebrew/locks"
    lock_dir.rmdir()  # Homebrew has not created its lock directory yet.
    result = f.run(TEST_INSTALLED="llvm\nnyamiiko/tools/llvm-head\nz3",
                   TEST_OUTDATED="z3", TEST_LLVM_STABLE_UPGRADE="1")
    assert result.returncode == 0, result.stdout
    events = f.events()
    stable = next(i for i, line in enumerate(events) if "automatic llvm_stable " in line)
    head = next(i for i, line in enumerate(events) if "automatic llvm_head " in line)
    bulk = events.index("brew upgrade --formula --fetch-HEAD z3")
    pin = f.root / "var/homebrew/pinned/llvm"
    assert stable < bulk < head and pin.resolve().name == "23.1.6", events
    assert (lock_dir / "update").is_file()
    assert not list(f.state.glob("llvm_*-before.json*"))
    f.assert_restored()


def cargo_linkage_before_llvm(f, pinned=False):
    result = f.run(TEST_INSTALLED="llvm\nrust\nlibgit2\njpeg-xl", TEST_OUTDATED="libgit2\njpeg-xl",
                   TEST_PINNED="llvm\nlibgit2" if pinned else "llvm", TEST_CARGO_NEEDS_LIBGIT2="1",
                   TEST_REQUIRE_NO_REPLAY="1")
    events = f.events()
    upgrade = "brew upgrade --formula --fetch-HEAD libgit2"
    stable = next(i for i, line in enumerate(events) if "automatic llvm_stable " in line)
    if pinned:
        assert result.returncode and upgrade not in events and "Cargo cannot load" in result.stdout, result.stdout
        assert "may have changed installed kegs" in result.stdout, result.stdout
    else:
        assert result.returncode == 0, result.stdout
        assert events.count(upgrade) == 1 and events.index(upgrade) < stable, events
        assert next(i for i, line in enumerate(events) if " run " in line and "jpeg-xl" in line) > stable
        assert "brew linkage --test" in events, events
    f.assert_restored()


def active_head_fetch_precedes_bulk_plan(f, fail=False):
    for short, version in (("exiftool", "HEAD-deadbee_1"), ("gh", "1.0")):
        keg = f.root / "Cellar" / short / version
        keg.mkdir(parents=True)
        (f.root / "opt" / short).symlink_to(keg)
    result = f.run(TEST_INSTALLED="llvm\nexiftool\ngh", TEST_OUTDATED="exiftool\ngh",
                   TEST_HEAD_FETCH_FAIL="1" if fail else "")
    events = f.events()
    fetch = events.index("brew fetch --formula --HEAD exiftool")
    plan = "brew upgrade --dry-run --formula --fetch-HEAD exiftool gh"
    if fail:
        assert result.returncode and plan not in events, result.stdout
        assert "brew upgrade --formula --fetch-HEAD exiftool gh" not in events
    else:
        assert result.returncode == 0 and fetch < events.index(plan), result.stdout
        assert (f.root / "prefetched-heads").read_text() == "exiftool"
    f.assert_restored()


def tap_fetch_before_upgrade(f, fail=False):
    for short, version in (("widget", "1.0"), ("custom", "HEAD-deadbee"), ("gh", "1.0")):
        keg = f.root / "Cellar" / short / version
        keg.mkdir(parents=True)
        (f.root / "opt" / short).symlink_to(keg)
    result = f.run(TEST_INSTALLED="llvm\nvendor/tools/widget\nvendor/tools/custom\ngh",
                   TEST_OUTDATED="widget\ncustom\ngh", TEST_TAP_FETCH_FAIL="1" if fail else "",
                   HOMEBREW_DOWNLOAD_CONCURRENCY="4")
    events = f.events()
    fetch = "brew fetch --formula --retry vendor/tools/widget"
    assert events.count(fetch) == 1, result.stdout
    plan = "brew upgrade --dry-run --formula --fetch-HEAD vendor/tools/widget vendor/tools/custom gh"
    apply = plan.replace(" --dry-run", "")
    if fail:
        assert result.returncode and plan not in events and apply not in events, result.stdout
    else:
        assert result.returncode == 0 and events.index(fetch) < events.index(plan) < events.index(apply), result.stdout
        assert events.count(apply) == 1
        assert (f.root / "prefetched-heads").read_text() == "vendor/tools/custom"
    assert (f.root / "var/homebrew/pinned/llvm").is_symlink()
    f.assert_restored()


def core_fetch_before_upgrade(f, fail=False):
    keg = f.root / "Cellar/protobuf/37.0"
    keg.mkdir(parents=True)
    (f.root / "opt/protobuf").symlink_to(keg)
    result = f.run(TEST_INSTALLED="llvm\nprotobuf", TEST_OUTDATED="protobuf",
                   TEST_CORE_FETCH_FAIL="1" if fail else "",
                   HOMEBREW_DOWNLOAD_CONCURRENCY="4")
    events = f.events()
    fetch = "brew fetch --formula --retry protobuf"
    plan = "brew upgrade --dry-run --formula --fetch-HEAD protobuf"
    assert events.count(fetch) == 1, events
    if fail:
        assert result.returncode and plan not in events and plan.replace(" --dry-run", "") not in events, result.stdout
    else:
        assert result.returncode == 0 and events.index(fetch) < events.index(plan), result.stdout
    f.assert_restored()


def zsh_head_build_jobs(f, drift=False):
    (f.root / "Cellar/zsh/HEAD-deadbee").mkdir(parents=True)
    (f.root / "opt/zsh").symlink_to(f.root / "Cellar/zsh/HEAD-deadbee")
    (f.root / "Cellar/miniupnpc/HEAD-deadbee").mkdir(parents=True)
    (f.root / "opt/miniupnpc").symlink_to(f.root / "Cellar/miniupnpc/HEAD-deadbee")
    result = f.run(TEST_INSTALLED="llvm\ngh\nzsh\nminiupnpc", TEST_OUTDATED="gh\nzsh\nminiupnpc", TEST_ZSH_RACE="1",
                   TEST_PLAN_DRIFT="1" if drift else "")
    assert (result.returncode != 0) == drift, result.stdout
    events = f.events()
    first = events.index("brew upgrade --formula --fetch-HEAD zsh")
    assert events.index("brew upgrade --dry-run --formula --fetch-HEAD zsh") < first
    assert "brew upgrade --formula --fetch-HEAD miniupnpc" in events
    assert first < events.index("brew upgrade --dry-run --formula --fetch-HEAD gh")
    assert ("brew upgrade --formula --fetch-HEAD gh" in events) != drift, events
    assert (f.root / "var/homebrew/pinned/llvm").is_symlink()
    if drift:
        assert "would modify protected formula llvm" in result.stdout, result.stdout
    f.assert_restored()


def moving_head(f, staged, *, pending=True, error=None, via_jxl=False):
    keg = f.root / "Cellar/imagemagick/HEAD-1111111"
    keg.mkdir(parents=True)
    (keg / "INSTALL_RECEIPT.json").write_text(json.dumps({
        "source": {"tap": "homebrew/core", "spec": "head", "scm_revision": "1" * 40}
    }))
    for link in ("opt/imagemagick", "var/homebrew/linked/imagemagick"):
        (f.root / link).symlink_to(keg)
    overrides = {"TEST_INSTALLED": "llvm\nimagemagick", "TEST_OUTDATED": "imagemagick",
                 "TEST_STAGED_HEAD": staged * 40, "TEST_BULK_STILL_OUTDATED": "imagemagick" if pending else ""}
    if via_jxl:
        overrides.update(TEST_INSTALLED="llvm\njpeg-xl\nimagemagick", TEST_OUTDATED="jpeg-xl\nimagemagick",
                         TEST_JXL_USERS="imagemagick")
    if error == "tap":
        overrides["TEST_RESULT_TAP"] = "unrelated/tap"
    if error == "sha":
        overrides["TEST_RESULT_REVISION"] = "a" * 40
    if error == "linkage":
        overrides["TEST_BATCH_BROKEN"] = "1"
    result = f.run(**overrides)
    expected = 0 if via_jxl and staged != "1" else 1
    attempts = f.events().count("brew upgrade --formula --fetch-HEAD imagemagick")
    assert attempts == expected, f"Expected {expected} ordinary builds, saw {attempts}\n{result.stdout}"
    assert bool(result.returncode) == bool(error), result.stdout
    if not error:
        assert "VERIFIED_HEAD imagemagick " + staged * 40 in result.stdout, result.stdout
        assert ("DEFERRED_HEAD imagemagick HEAD-3333333" in result.stdout) == pending, result.stdout
        assert "STILL_OUTDATED imagemagick" not in result.stdout, result.stdout
    if error == "unchanged":
        assert "STILL_OUTDATED imagemagick" in result.stdout, result.stdout
    f.assert_restored()


def linked_sample(f):
    keg = f.root / "Cellar/sample/1.0"
    (keg / "bin").mkdir(parents=True)
    (keg / "INSTALL_RECEIPT.json").write_text('{"source":{"tap":"homebrew/core","spec":"stable"}}')
    (keg / "bin/tool").write_text("example")
    (keg / "bin/tool").chmod(0o755)
    (f.root / "opt/sample").symlink_to(keg)
    (f.root / "var/homebrew/linked/sample").symlink_to(keg)
    (f.bin / "tool").symlink_to(keg / "bin/tool")
    return keg


def lost_activation(f, loss, failed=False, foreign=False):
    keg = linked_sample(f)
    result = f.run(TEST_INSTALLED="llvm\nsample", TEST_OUTDATED="sample", TEST_LOST_ACTIVATION=loss,
                   TEST_EXIT_AFTER_LINK_LOSS="1" if failed else "", TEST_REPLACE_PUBLIC="1" if foreign else "",
                   TEST_REQUIRE_NO_REPLAY="1")
    pending = f.state / "formula-links-pending.json"
    if loss == "bin/tool" and not foreign:
        assert (result.returncode != 0) == failed and "Restored " in result.stdout, result.stdout
        assert (f.bin / "tool").resolve(strict=True) == keg / "bin/tool" and not pending.exists()
        if failed:
            assert "34" in result.stdout, result.stdout
        f.assert_restored()
        return
    assert result.returncode != 0 and "sample" in result.stdout and loss in result.stdout, result.stdout
    if failed:
        assert "34" in result.stdout, result.stdout
    assert f.events().count("brew upgrade --formula --fetch-HEAD sample") == 1
    assert pending.is_file(), result.stdout
    (f.root / "events").write_text("")
    retry = f.run(TEST_INSTALLED="llvm\nsample", TEST_OUTDATED="")
    assert retry.returncode != 0 and "brew update" not in f.events(), retry.stdout
    if foreign:
        assert (f.root / loss).read_text() == "user-owned"
        (f.root / loss).unlink()
    (f.root / loss).symlink_to(keg if "linked/" in loss else keg / "bin/tool")
    retry = f.run(TEST_INSTALLED="llvm\nsample", TEST_OUTDATED="")
    assert retry.returncode == 0 and not pending.exists(), retry.stdout
    f.assert_restored()


def llvm_update_lock_guard(f, kind):
    lock = f.root / "var/homebrew/locks/update"
    protected = f.root / "existing-lock"
    protected.write_text("keep lock contents")
    if kind == "held":
        lock = protected.rename(lock)
        with lock.open() as handle:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = f.run()
            assert os.fstat(handle.fileno()).st_ino == lock.stat().st_ino
        assert "already locked" in result.stdout, result.stdout
    else:
        if kind == "symlink":
            lock.symlink_to(protected)
        else:
            os.link(protected, lock)
        result = f.run()
        assert "Unexpected Homebrew update lock" in result.stdout, result.stdout
    assert result.returncode != 0, result.stdout
    assert not any("automatic llvm_" in line for line in f.events()), f.events()
    assert lock.read_text() == "keep lock contents"


def rolling_llvm_without_compatibility_keg(f, missing=False, implicit=False):
    opt = f.root / "opt/llvm"
    pin = f.root / "var/homebrew/pinned/llvm"
    rack = f.root / "Cellar/llvm"
    opt.unlink()
    pin.unlink()
    receipt = rack / "23.1.5/INSTALL_RECEIPT.json"
    receipt.unlink()
    receipt.parent.rmdir()
    rack.rmdir()
    result = f.run(TEST_PINNED="", TEST_INSTALLED="nyamiiko/tools/llvm-head\nz3",
                   TEST_OUTDATED="z3", TEST_MISSING="rust: llvm" if missing else "",
                   TEST_BULK_PLAN_DEPENDENCY="llvm" if implicit else "")
    events = f.events()
    assert not any("automatic llvm_stable " in line for line in events), events
    if missing:
        assert result.returncode != 0 and "rust: llvm" in result.stdout, result.stdout
        assert not any(line.startswith("brew upgrade ") for line in events), events
    elif implicit:
        assert result.returncode != 0 and "would modify protected formula llvm" in result.stdout, result.stdout
        assert "brew upgrade --formula --fetch-HEAD z3" not in events, events
    else:
        assert result.returncode == 0, result.stdout
        assert "brew upgrade --formula --fetch-HEAD z3" in events, events
        assert any("automatic llvm_head " in line for line in events), events
    assert not (opt.exists() or pin.exists() or rack.exists()), events
    f.assert_restored()


def llvm_stable_failure_stops_before_dependants(f):
    result = f.run(TEST_OUTDATED="z3", TEST_LLVM_STABLE_FAIL="1")
    assert result.returncode != 0 and "synthetic stable LLVM failure" in result.stdout, result.stdout
    assert not any(line.startswith("brew upgrade ") for line in f.events())
    assert (f.root / "var/homebrew/pinned/llvm").resolve().name == "23.1.5"


def incomplete_llvm_update_preserves_journal(f):
    journal = f.state / "llvm_head-before.json"
    journal.write_text('{"earlier":"transaction"}')
    result = f.run(TEST_OUTDATED="z3")
    assert result.returncode != 0 and "LLVM restoration was incomplete" in result.stdout, result.stdout
    assert not any(line == "brew update" or line.startswith("brew upgrade ") for line in f.events())
    assert journal.read_text() == '{"earlier":"transaction"}'


def llvm_preview_failure_keeps_completed_formula_updates(f, restored=True):
    result = f.run(TEST_INSTALLED="llvm\nnyamiiko/tools/llvm-head\nz3",
                   TEST_OUTDATED="z3", TEST_BULK_STILL_OUTDATED="z3",
                   TEST_LLVM_HEAD_FAIL="recovered" if restored else "incomplete")
    assert result.returncode != 0, result.stdout
    assert "synthetic LLVM preview interruption" in result.stdout, result.stdout
    events = f.events()
    assert events.count("brew upgrade --formula --fetch-HEAD ggml") == 1, events
    assert events.count("brew upgrade --formula --fetch-HEAD llama.cpp") == 1, events
    if restored:
        assert "Homebrew still reports outdated formulae: z3" in result.stdout, result.stdout
        assert "LLVM preview update did not complete; previous links restored: synthetic LLVM build failure" in result.stdout, result.stdout
        assert "HEAD sync transaction: OK" in result.stdout, result.stdout
        assert not list(f.state.glob("llvm_*-before.json*"))
    else:
        assert "LLVM restoration was incomplete" in result.stdout, result.stdout
        assert "previous links restored" not in result.stdout, result.stdout
        assert (f.state / "llvm_head-before.json").exists()
    f.assert_restored()


def llvm_preflight_diagnostic_reaches_summary(f):
    result = f.run(TEST_INSTALLED="llvm\nnyamiiko/tools/llvm-head\nz3", TEST_LLVM_HEAD_FAIL="preflight")
    assert result.returncode != 0, result.stdout
    assert "no pending recovery journal: fetched commit differs from official main" in result.stdout, result.stdout
    assert not list(f.state.glob("llvm_*-before.json*")) and not list(f.state.glob(".llvm-update-*"))
    f.assert_restored()


def successful_bulk_upgrade_leaves_outdated_formula(f):
    result = f.run(TEST_OUTDATED="z3\natuin", TEST_RUST_HEALTH="healthy",
                   TEST_BULK_STILL_OUTDATED="z3")
    assert result.returncode != 0, result.stdout
    assert "Homebrew still reports outdated formulae: z3" in result.stdout, result.stdout
    events = f.events()
    [initial, verified] = [i for i, line in enumerate(events)
                           if line == "brew outdated --formula --fetch-HEAD --json=v2 z3 atuin"]
    assert initial < events.index("brew upgrade --formula --fetch-HEAD z3 atuin") < verified, events
    f.assert_restored()


def media_formula_statuses_use_existing_scans(f, remains=False):
    target = "homebrew-ffmpeg/ffmpeg/ffmpeg"
    result = f.run(TEST_INSTALLED=f"llvm\n{target}\nlibavif\nopencv",
                   TEST_PINNED="llvm\nopencv", TEST_OUTDATED="ffmpeg",
                   TEST_BULK_STILL_OUTDATED="ffmpeg" if remains else "")
    assert (result.returncode != 0) == remains, result.stdout
    for expected in (
            f"CHECKING {target}", "CURRENT libavif",
            "SKIPPED opencv: protected or pinned", f"UPDATE_PENDING {target}",
            f"{'STILL_OUTDATED' if remains else 'UPDATED'} {target}"):
        assert expected in result.stdout, result.stdout
    scans = [line for line in f.events() if line.startswith("brew outdated ")]
    assert scans == [
        f"brew outdated --formula --fetch-HEAD --json=v2 {target} libavif",
        f"brew outdated --formula --fetch-HEAD --json=v2 {target}",
    ], scans
    f.assert_restored()


def successful_jpeg_xl_upgrade_leaves_outdated_formula(f):
    target = "nyamiiko/headfixes/jpeg-xl"
    result = f.run(TEST_INSTALLED=f"llvm\n{target}", TEST_OUTDATED="jpeg-xl",
                   TEST_JXL_STILL_OUTDATED="1")
    assert result.returncode != 0, result.stdout
    assert f"Homebrew still reports outdated formulae: {target}" in result.stdout, result.stdout
    events = f.events()
    [initial, verified] = [i for i, line in enumerate(events)
                           if line == f"brew outdated --formula --fetch-HEAD --json=v2 {target}"]
    [transaction] = [i for i, line in enumerate(events) if line.startswith("brew ruby ") and " run " in line]
    assert initial < transaction < verified, events
    assert not any(line.startswith("brew upgrade ") and target in line for line in events), events
    f.assert_restored()


def outdated_failure_propagates(f, mode):
    result = f.run(TEST_OUTDATED="atuin", TEST_OUTDATED_MODE=mode,
                   TEST_RUST_HEALTH="healthy")
    assert result.returncode != 0, result.stdout
    assert "brew uses --installed --include-build --formula rust" not in f.events(), f.events()
    assert "brew upgrade --formula --fetch-HEAD atuin" not in f.events(), f.events()
    f.assert_restored()


def no_candidates_skip_scan(f):
    result = f.run(TEST_INSTALLED="llvm\ntopgrade")
    assert result.returncode == 0, result.stdout
    assert "No eligible installed formulae; skipping outdated scan" in result.stdout
    assert not any(line.startswith("brew outdated ") for line in f.events()), f.events()
    assert not any(line.startswith("brew upgrade ") and line.endswith("bulk") for line in f.events()), f.events()
    f.assert_restored()


def inherited_git_config_preserved(f):
    result = f.run(TEST_OUTDATED="", TEST_RUST_HEALTH="healthy")
    assert result.returncode == 0, result.stdout
    expected = ("gitconfig count=2 key0=core.pager value0=fixture-pager "
                "key1=url.https://github.com/exiftool/exiftool.git.insteadOf "
                "value1=https://git.code.sf.net/p/exiftool/code.git")
    assert expected in f.events(), f.events()
    f.assert_restored()


def malformed_git_config_count_recovers_first(f):
    f.journal()
    result = f.run(GIT_CONFIG_COUNT="not-a-number")
    assert result.returncode != 0 and "malformed inherited GIT_CONFIG_COUNT" in result.stdout, result.stdout
    f.assert_restored()
    assert "brew update" not in f.events(), f.events()


def missing_llvm_pin_stops_before_updates(f):
    result = f.run(TEST_PINNED="")
    assert result.returncode != 0 and "Homebrew llvm must remain pinned" in result.stdout, result.stdout
    assert "brew update" not in f.events(), f.events()
    f.assert_restored()


def list_failure_propagates(f, which):
    result = f.run(TEST_FAIL_LIST=which)
    expected = "unable to enumerate pinned" if which == "pinned" else "unable to enumerate installed"
    assert result.returncode != 0 and expected in result.stdout, result.stdout
    assert "brew update" not in f.events(), f.events()
    f.assert_restored()


def updated_list_failure(f):
    list_failure_propagates(f, "installed")


def pinned_list_failure(f):
    list_failure_propagates(f, "pinned")


def exact_tap_name(f):
    target = "example/tools/libsndfile"
    result = f.run(TEST_INSTALLED=f"llvm\n{target}", TEST_OUTDATED="libsndfile")
    assert result.returncode == 0, result.stdout
    assert f"brew upgrade --formula --fetch-HEAD {target}" in f.events(), f.events()
    f.assert_restored()


def preserve_formula_metadata(f):
    for path in f.original:
        path.chmod(0o640)
        os.utime(path, ns=(1_570_000_000_000_000_000, 1_570_000_000_123_456_789))
    before = [(p.stat().st_mode, p.stat().st_mtime_ns) for p in f.original]
    result = f.run(TEST_FAIL="llama.cpp")
    assert result.returncode != 0 and "injected upgrade failure" in result.stdout, result.stdout
    f.assert_restored()
    assert [(p.stat().st_mode, p.stat().st_mtime_ns) for p in f.original] == before


def refuses_posix_lock_contention(f):
    with (f.state / "lock").open("a") as lock:
        fcntl.lockf(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        result = f.run()
    assert result.returncode != 0 and "HEAD-sync lock" in result.stdout, result.stdout
    assert not f.events(), f.events()
    f.assert_restored()


def refuses_symlinked_journal(f):
    f.journal()
    journal = f.state / "active"
    relocated = f.root / "outside-journal"
    journal.rename(relocated)
    journal.symlink_to(relocated)
    before = [p.read_bytes() for p in f.original]
    result = f.run()
    assert result.returncode != 0 and "unsafe transaction journal" in result.stdout, result.stdout
    assert journal.is_symlink() and [p.read_bytes() for p in f.original] == before
    assert "brew update" not in f.events(), f.events()


def llvm_link_rejected(f, mode):
    pin = f.root / "var/homebrew/pinned/llvm"
    opt = f.root / "opt/llvm"
    if mode == "mismatch":
        keg = f.root / "Cellar/llvm/23.1.4"
        keg.mkdir()
        pin.unlink()
        pin.symlink_to(keg)
    elif mode == "head":
        keg = f.root / "Cellar/llvm/HEAD-deadbee"
        keg.mkdir()
        (keg / "INSTALL_RECEIPT.json").write_text(json.dumps({"source": {"spec": "head"}}))
        pin.unlink()
        opt.unlink()
        pin.symlink_to(keg)
        opt.symlink_to(keg)
    elif mode == "receipt":
        (f.root / "Cellar/llvm/23.1.5/INSTALL_RECEIPT.json").write_text(json.dumps({"source": {"spec": "head"}}))
    elif mode == "dangling":
        pin.unlink()
        pin.symlink_to(f.root / "Cellar/llvm/missing")
    elif mode == "outside":
        keg = f.root / "outside/23.1.5"
        keg.mkdir(parents=True)
        pin.unlink()
        opt.unlink()
        pin.symlink_to(keg)
        opt.symlink_to(keg)
    elif mode == "missing_receipt":
        (f.root / "Cellar/llvm/23.1.5/INSTALL_RECEIPT.json").unlink()
    elif mode == "not_link":
        pin.unlink()
        pin.mkdir()
    elif mode == "receipt_symlink":
        receipt = f.root / "Cellar/llvm/23.1.5/INSTALL_RECEIPT.json"
        target = f.root / "other-receipt.json"
        target.write_text(json.dumps({"source": {"spec": "stable"}}))
        receipt.unlink()
        receipt.symlink_to(target)
    elif mode == "receipt_oversize":
        (f.root / "Cellar/llvm/23.1.5/INSTALL_RECEIPT.json").write_bytes(b" " * (256 * 1024 + 1))
    result = f.run()
    assert result.returncode != 0 and "LLVM" in result.stdout, result.stdout
    assert "brew update" not in f.events(), f.events()
    assert not any(line.startswith("brew upgrade ") for line in f.events()), f.events()
    f.assert_restored()


def llvm_mismatch_still_recovers_existing_journal(f):
    f.journal()
    keg = f.root / "Cellar/llvm/23.1.4"
    keg.mkdir()
    pin = f.root / "var/homebrew/pinned/llvm"
    pin.unlink()
    pin.symlink_to(keg)
    result = f.run()
    assert result.returncode != 0 and "same LLVM Cellar keg" in result.stdout, result.stdout
    assert "brew update" not in f.events(), f.events()
    f.assert_restored()


def llvm_pin_changed_during_update(f):
    result = f.run(TEST_SWITCH_LLVM_PIN_AFTER_UPDATE="1")
    assert result.returncode != 0 and "same LLVM Cellar keg" in result.stdout, result.stdout
    assert "brew update" in f.events(), f.events()
    assert not any(line.startswith("brew upgrade ") for line in f.events()), f.events()
    f.assert_restored()


def refuses_pinned_pair(f):
    result = f.run(TEST_PINNED="llvm\nllama.cpp")
    assert result.returncode != 0 and "cannot be upgraded while either formula is pinned" in result.stdout, result.stdout
    assert "brew update" not in f.events(), f.events()
    f.assert_restored()


def paused_upgrade(f, **overrides):
    env = f.env | {"TEST_HEADSYNC_NATIVE_CHILD": "1", "TEST_PAUSE_UPGRADE": "ggml"} | overrides
    return subprocess.Popen(command, env=env, text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, start_new_session=True)


def wait_for_paused_upgrade(f, child):
    deadline = time.monotonic() + 10
    while child.poll() is None and not (f.root / "upgrade-paused").exists() and time.monotonic() < deadline:
        time.sleep(0.02)
    assert (f.root / "upgrade-paused").exists(), "mock upgrade never reached the paired transaction"


def terminate_group(child):
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    child.communicate(timeout=5)


def hard_interruption_recovers(f):
    with paused_upgrade(f) as child:
        try:
            wait_for_paused_upgrade(f, child)
        finally:
            terminate_group(child)
    journal = f.state / "active"
    assert journal.is_dir() and all(sha in p.read_text() for p in f.original)
    result = f.run(TEST_FAIL="update")
    assert result.returncode != 0 and "HEAD-sync transaction recovered" in result.stdout, result.stdout
    f.assert_restored()


def interrupted_formula_activation(f):
    keg = linked_sample(f)
    with paused_upgrade(f, TEST_PAUSE_UPGRADE="bulk", TEST_INSTALLED="llvm\nsample", TEST_OUTDATED="sample") as child:
        try:
            wait_for_paused_upgrade(f, child)
            assert (f.state / "formula-links-pending.json").is_file()
            (f.bin / "tool").unlink()
        finally:
            terminate_group(child)
    (f.root / "events").write_text("")
    result = f.run(TEST_INSTALLED="llvm\nsample", TEST_OUTDATED="")
    assert result.returncode == 0 and "Restored " in result.stdout and "bin/tool" in result.stdout, result.stdout
    assert (f.root / "var/homebrew/pinned/llvm").is_symlink()
    assert (f.bin / "tool").resolve(strict=True) == keg / "bin/tool"
    result = f.run(TEST_INSTALLED="llvm\nsample", TEST_OUTDATED="")
    assert result.returncode == 0 and not (f.state / "formula-links-pending.json").exists(), result.stdout
    assert "brew upgrade --formula --fetch-HEAD sample" not in f.events()
    f.assert_restored()


def deferred_parent_signal(f, sig):
    with paused_upgrade(f) as child:
        try:
            wait_for_paused_upgrade(f, child)
            os.kill(child.pid, sig)
            competing = f.run()
            assert competing.returncode != 0 and "HEAD-sync lock" in competing.stdout, competing.stdout
            assert child.poll() is None and all(sha in p.read_text() for p in f.original)
            (f.root / "upgrade-release").touch()
            output, _ = child.communicate(timeout=5)
            assert child.returncode == 128 + sig and "HEAD-sync transaction recovered" in output, output
            assert "brew upgrade --formula --fetch-HEAD llama.cpp" not in f.events()
        except Exception:
            terminate_group(child)
            raise
    f.assert_restored()


cases = [
    ("dirty core stops before brew update", lambda f: clean_guard(f, "dirty")),
    ("failed git status stops before brew update", lambda f: clean_guard(f, "fail")),
    ("recover partially applied journal", recover),
    ("preserve unexpected external edit", lambda f: refusal(f, "foreign")),
    ("preserve incomplete journal", lambda f: refusal(f, "incomplete")),
    ("ggml failure recovers and retries", lambda f: upgrade_failure(f, "ggml")),
    ("llama failure recovers and retries", lambda f: upgrade_failure(f, "llama.cpp")),
    ("bulk failure recovers and retries", lambda f: upgrade_failure(f, "bulk")),
    ("repeat successful update", idempotent),
    ("other Homebrew Rust dependent stops", rust_guard),
    ("healthy Homebrew Rust permits its dependent", rust_healthy),
    ("old HEAD keg does not change active result", stale_head_is_not_active),
    ("mismatched active HEAD is rejected", wrong_active_head),
    ("dangling pending file is preserved before journal", dangling_pending),
    ("different full revision with same short SHA is rejected", different_full_revision),
    ("LLVM and Topgrade excluded from HEAD scan", pin_scan_exclusions),
    ("unrelated pinned formula excluded exactly", unrelated_pin_excluded),
    ("outdated exit 1 with nonempty JSON succeeds", outdated_exit_one_nonempty_is_parsed),
    ("malformed outdated JSON fails closed", lambda f: outdated_failure_propagates(f, "malformed")),
    ("outdated exit 1 with empty JSON fails closed", lambda f: outdated_failure_propagates(f, "one-empty")),
    ("outdated operational error propagates", lambda f: outdated_failure_propagates(f, "operational")),
    ("newly pinned outdated formula fails closed", lambda f: outdated_failure_propagates(f, "newly-pinned")),
    ("unselected outdated formula fails closed", lambda f: outdated_failure_propagates(f, "unselected")),
    ("duplicate outdated formula fails closed", lambda f: outdated_failure_propagates(f, "duplicate")),
    ("empty candidate set skips outdated and bulk upgrade", no_candidates_skip_scan),
    ("inherited Git config retained with exact ExifTool rewrite", inherited_git_config_preserved),
    ("malformed Git config fails after journal recovery", malformed_git_config_count_recovers_first),
    ("missing LLVM pin stops before updates", missing_llvm_pin_stops_before_updates),
    ("installed formula enumeration error propagates", updated_list_failure),
    ("pinned formula enumeration error propagates", pinned_list_failure),
]
if native:
    cases += [
        ("JPEG XL consumer already rebuilt at a verified HEAD", lambda f: moving_head(f, "2", via_jxl=True)),
        ("JPEG XL repair cannot hide an unchanged consumer", lambda f: moving_head(f, "1", error="unchanged", via_jxl=True)),
        ("JPEG XL repair cannot hide a mismatched receipt", lambda f: moving_head(f, "2", error="sha", via_jxl=True)),
        ("HEAD moves after staging, do not build twice", lambda f: moving_head(f, "2")),
        ("HEAD moves before staging, report the staged commit", lambda f: moving_head(f, "3", pending=False)),
        ("old HEAD is not a successful upgrade", lambda f: moving_head(f, "1", error="unchanged")),
        ("moved HEAD cannot hide foreign ownership", lambda f: moving_head(f, "2", error="tap")),
        ("moved HEAD cannot hide a mismatched receipt", lambda f: moving_head(f, "2", error="sha")),
        ("moved HEAD cannot hide broken linkage", lambda f: moving_head(f, "2", error="linkage")),
        ("JPEG XL and installed dependents use one coordinated upgrade", lambda f: jpeg_xl_abi_transaction(f, "vips\nhomebrew-ffmpeg/ffmpeg/ffmpeg")),
        ("JPEG XL with no declared dependents still uses the transaction", lambda f: jpeg_xl_abi_transaction(f, "")),
        ("JPEG XL rollback stops the rest of the batch", lambda f: jpeg_xl_abi_transaction(f, "vips", True)),
        ("JPEG XL repair runs even with no outdated formulas", jpeg_xl_repairs_current_provider),
        ("Interrupted JPEG XL recovery runs before Homebrew refresh", jpeg_xl_recovers_before_brew_refresh),
        ("Pending JPEG XL recovery prevents Homebrew refresh", lambda f: jpeg_xl_recovers_before_brew_refresh(f, True)),
        ("rolling Z3 restores LLVM before other formulae", rolling_z3_abi_boundary),
        ("unrecoverable Z3 ABI stops the next batch and restores the pin", lambda f: rolling_z3_abi_boundary(f, True)),
        ("broken linkage after a successful Homebrew command is a failure", broken_post_upgrade_linkage_fails),
        ("broken linkage with zero outdated formulae is still a failure", lambda f: broken_post_upgrade_linkage_fails(f, "")),
        ("protobuf repair recovers before refresh and brackets ordinary upgrades", protobuf_repair_order),
        ("protobuf repairs after partially failed bulk upgrade", lambda f: protobuf_repair_order(f, True)),
        ("pair repair recovers before refresh and brackets ordinary upgrades", pair_consumer_repair_order),
        ("pair repair failure recovers before reporting failure", pair_consumer_repair_failure_recovers),
        ("Whisper compatibility overlay is scoped and restored", whisper_compat_overlay_is_restored),
        ("interrupted Whisper overlay is restored before pair kegs", whisper_overlay_recovers_before_pair_kegs),
        ("remaining LLVM pin is suspended while ordinary formulae upgrade", remaining_llvm_pin_is_suspended_for_upgrades),
        ("remaining formula failure restores exact stable LLVM pin", remaining_upgrade_failure_restores_exact_llvm_pin),
        ("remaining formula preflight refuses an unjournaled LLVM upgrade", remaining_llvm_dependency_plan_fails_closed),
        ("implicit synchronized providers cannot bypass their own transaction", lambda f: remaining_llvm_dependency_plan_fails_closed(f, "llama.cpp")),
        ("an interrupted ordinary upgrade verifies activation on restart", interrupted_formula_activation),
        ("stable LLVM runs before its consumers and preview runs after", llvm_channels_run_in_order),
        ("Cargo's libgit2 bottle is updated before LLVM and JPEG XL", cargo_linkage_before_llvm),
        ("an explicitly pinned libgit2 remains untouched when Cargo is broken", lambda f: cargo_linkage_before_llvm(f, True)),
        ("only active HEAD sources are fetched before the bulk plan", active_head_fetch_precedes_bulk_plan),
        ("failed HEAD fetch stops before the ordinary package plan or writes", lambda f: active_head_fetch_precedes_bulk_plan(f, True)),
        ("prefetch third-party stable releases separately from active HEADs", tap_fetch_before_upgrade),
        ("prefetch stable core bottles before formula mutations", core_fetch_before_upgrade),
        ("failed core download prevents any formula writes", lambda f: core_fetch_before_upgrade(f, True)),
        ("failed tap download prevents bulk writes", lambda f: tap_fetch_before_upgrade(f, True)),
        ("Zsh and miniupnpc HEAD use single make jobs in mixed formula upgrades", zsh_head_build_jobs),
        ("an intervening write invalidates the second batch's dry-run", lambda f: zsh_head_build_jobs(f, True)),
        ("a successful upgrade must retain an exposed command", lambda f: lost_activation(f, "bin/tool")),
        ("an occupied public path is preserved across retries", lambda f: lost_activation(f, "bin/tool", foreign=True)),
        ("a failed batch retains the command error and foreign file", lambda f: lost_activation(f, "bin/tool", failed=True, foreign=True)),
        ("a successful upgrade must retain its previously linked keg", lambda f: lost_activation(f, "var/homebrew/linked/sample")),
        ("partial package failure reports a lost command as well", lambda f: lost_activation(f, "bin/tool", True)),
        ("held Homebrew update lock prevents LLVM writes", lambda f: llvm_update_lock_guard(f, "held")),
        ("symlinked Homebrew update lock is refused", lambda f: llvm_update_lock_guard(f, "symlink")),
        ("hardlinked Homebrew update lock is refused", lambda f: llvm_update_lock_guard(f, "hardlink")),
        ("rolling LLVM alone runs without installing stable LLVM", rolling_llvm_without_compatibility_keg),
        ("missing compatibility ABI stops rolling-only maintenance", lambda f: rolling_llvm_without_compatibility_keg(f, missing=True)),
        ("rolling-only maintenance rejects an implicit LLVM install", lambda f: rolling_llvm_without_compatibility_keg(f, implicit=True)),
        ("stable LLVM failure stops dependency upgrades", llvm_stable_failure_stops_before_dependants),
        ("an incomplete LLVM update preserves its journal", incomplete_llvm_update_preserves_journal),
        ("recovered LLVM preview failure retains partial formula results", llvm_preview_failure_keeps_completed_formula_updates),
        ("LLVM preflight failure reports the worker diagnosis", llvm_preflight_diagnostic_reaches_summary),
        ("LLVM preview failure with incomplete restoration remains hard failure", lambda f: llvm_preview_failure_keeps_completed_formula_updates(f, False)),
        ("bulk upgrade exit 0 with a remaining outdated formula is incomplete", successful_bulk_upgrade_leaves_outdated_formula),
        ("media formulas report current, upgraded and pinned from existing scans", media_formula_statuses_use_existing_scans),
        ("media formulas remaining outdated are reported without success", lambda f: media_formula_statuses_use_existing_scans(f, True)),
        ("JPEG XL transaction exit 0 with an outdated target is incomplete", successful_jpeg_xl_upgrade_leaves_outdated_formula),
        ("current dirty tap checks the tracker and preserves its local files", lambda f: dirty_tap_preserves_checkout(f, "current")),
        ("self-remote tap has no pending upstream refresh", lambda f: dirty_tap_preserves_checkout(f, "current", self_remote=True)),
        ("disjoint dirty tap fast-forward preserves index and working files", lambda f: dirty_tap_preserves_checkout(f, "fast-forward", self_remote=True)),
        ("staged path overlap leaves local edits and tracking separate", lambda f: dirty_tap_preserves_checkout(f, "overlap", self_remote=True)),
        ("diverged dirty tap is deferred without creating a merge", lambda f: dirty_tap_preserves_checkout(f, "diverged", self_remote=True)),
        ("ignored file is protected when upstream starts tracking it", lambda f: dirty_tap_preserves_checkout(f, "ignored-overlap", self_remote=True)),
        ("clean tap with local commits uses guarded refresh", lambda f: dirty_tap_preserves_checkout(f, "ahead", self_remote=True)),
        ("core catalog fetch failure prevents formula upgrades", lambda f: dirty_tap_preserves_checkout(f, "current", "fetch-core")),
        ("Homebrew self update failure is reported while other catalogs refresh", lambda f: dirty_tap_preserves_checkout(f, "current", "fetch-brew-repo")),
        ("clean tap merge failure still upgrades from the refreshed core catalog", lambda f: dirty_tap_preserves_checkout(f, "current", "merge-clean-tap")),
        ("existing tap conflict stops before either mutation", lambda f: tap_conflict_stops_before_pair(f, False)),
        ("tap conflict after refresh stops before either keg upgrade", lambda f: tap_conflict_stops_before_pair(f, True)),
        ("exit 1 without JSON retains the Homebrew diagnostic", outdated_exit_one_without_json_explains_error),
        ("LLVM mismatched pin stops before mutation", lambda f: llvm_link_rejected(f, "mismatch")),
        ("LLVM mismatch still recovers existing journal", llvm_mismatch_still_recovers_existing_journal),
        ("LLVM pin change during update stops before formula patch", llvm_pin_changed_during_update),
        ("LLVM HEAD pin stops before mutation", lambda f: llvm_link_rejected(f, "head")),
        ("LLVM non-stable receipt stops before mutation", lambda f: llvm_link_rejected(f, "receipt")),
        ("LLVM dangling pin stops before mutation", lambda f: llvm_link_rejected(f, "dangling")),
        ("LLVM keg outside cellar stops before mutation", lambda f: llvm_link_rejected(f, "outside")),
        ("LLVM missing receipt stops before mutation", lambda f: llvm_link_rejected(f, "missing_receipt")),
        ("LLVM non-symlink pin stops before mutation", lambda f: llvm_link_rejected(f, "not_link")),
        ("LLVM symlinked receipt stops before mutation", lambda f: llvm_link_rejected(f, "receipt_symlink")),
        ("LLVM oversized receipt stops before mutation", lambda f: llvm_link_rejected(f, "receipt_oversize")),
        ("pinned dependency failure stops both keg upgrades", blocked_pair_does_not_upgrade),
        ("mismatched active pair stops before remaining enumeration", mismatched_pair_stops_remaining),
        ("tap-qualified formula name survives the exact scan and upgrade", exact_tap_name),
        ("restored formulae retain original mode and nanosecond mtime", preserve_formula_metadata),
        ("legacy POSIX lock excludes the Rust updater", refuses_posix_lock_contention),
        ("symlinked journal is preserved without following it", refuses_symlinked_journal),
        ("pinned synchronized pair stops before updates", refuses_pinned_pair),
        ("SIGKILL after both formulae were patched replays the journal", hard_interruption_recovers),
        ("parent-only SIGTERM waits for brew and restores both formulae", lambda f: deferred_parent_signal(f, signal.SIGTERM)),
        ("parent-only SIGHUP waits for brew and restores both formulae", lambda f: deferred_parent_signal(f, signal.SIGHUP)),
    ]
results = [case(name, callback) for name, callback in cases]
if native and results and all(results):
    print("Native HEAD-sync suite passed")
raise SystemExit(0 if all(results) else 1)
