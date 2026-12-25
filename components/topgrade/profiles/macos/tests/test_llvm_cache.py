"""Exercise the LLVM cache with a synthetic Git repository and no network."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import unittest


WORKER = Path(__file__).resolve().parents[3] / "src/studio/llvm.rb"
BREW = shutil.which("brew") if sys.platform == "darwin" else None


@unittest.skipUnless(BREW, "requires macOS Homebrew Ruby")
class LlvmCacheTests(unittest.TestCase):
    def test_cache_publication_and_reuse(self):
        harness = r"""
require "pathname"

worker = ARGV.fetch(0)
definitions, driver = File.binread(worker).split("$stdout.sync = true", 2)
raise "Could not locate the worker driver" unless driver
eval(definitions, TOPLEVEL_BINDING, worker)

Dir.mktmpdir do |temporary|
  directory = Pathname(File.realpath(temporary))
  repo = directory/"fixture"
  git = "/usr/bin/git"
  llvm_capture(git, "init", "--quiet", "-b", "main", repo.to_s)
  llvm_capture(git, "-C", repo.to_s, "config", "uploadpack.allowFilter", "true")
  File.write(repo/"example.txt", "synthetic source\n")
  llvm_capture(git, "-C", repo.to_s, "add", "example.txt")
  llvm_capture(git, "-C", repo.to_s, "-c", "user.name=Synthetic Fixture",
               "-c", "user.email=fixture@example.invalid", "commit", "--quiet", "-m", "Fixture")
  revision = llvm_capture(git, "-C", repo.to_s, "rev-parse", "HEAD")
  Object.send(:remove_const, :LLVM_REMOTE)
  Object.const_set(:LLVM_REMOTE, "file://#{repo}")
  cache = directory/"llvm-head--git"

  begin
    llvm_prepare_head_cache(cache, "0" * 40)
    raise "Stale commit was accepted"
  rescue RuntimeError => error
    raise unless error.message.include?("fetched #{revision}") && error.message.end_with?("Review the new revision first.")
  end
  raise "Stale fetch left staging files" unless Dir.children(directory) == ["fixture"]

  llvm_prepare_head_cache(cache, revision)
  raise "Wrong cache content" unless File.read(cache/"example.txt") == "synthetic source\n"
  raise "Wrong cache commit" unless llvm_capture(git, "-C", cache.to_s, "rev-parse", "HEAD") == revision
  short = llvm_capture(git, "-C", cache.to_s, "rev-parse", "--short=7", revision)
  formula = Struct.new(:version, :selected) do
    def update_head_version = version.update_commit(selected)
    def pkg_version = version
  end.new(Version.new("HEAD"), short)
  llvm_verify_head_candidate(formula, cache, revision)
  formula.selected = "deadbeef"
  begin
    llvm_verify_head_candidate(formula, cache, revision)
    raise "Keg from a different HEAD was accepted"
  rescue RuntimeError => error
    raise unless error.message.include?("expected HEAD-#{short}")
  end
  begin
    llvm_verify_head_candidate(formula, cache, "0" * 40)
    raise "Unreviewed source was accepted"
  rescue RuntimeError => error
    raise unless error.message.start_with?("LLVM main changed during fetch")
  end
  shallow = llvm_capture(git, "-C", cache.to_s, "rev-parse", "--is-shallow-repository")
  filter = llvm_capture(git, "-C", cache.to_s, "config", "remote.origin.partialclonefilter")
  raise "Expected a non-shallow partial clone" unless shallow == "false" && filter == "blob:none"

  File.write(repo/"example.txt", "second official commit\n")
  llvm_capture(git, "-C", repo.to_s, "-c", "user.name=Synthetic Fixture",
               "-c", "user.email=fixture@example.invalid", "commit", "--quiet", "-am", "Advance main")
  newer = llvm_upstream
  begin
    llvm_verify_head_candidate(formula, cache, newer, rolling: true)
    raise "Stale cache was accepted"
  rescue RuntimeError => error
    raise unless error.message.include?("official main is #{newer}")
  end
  Dir.mktmpdir("rolling-", directory) do |staging|
    fresh = Pathname(staging)/"llvm-head--git"
    prepared = llvm_prepare_head_cache(fresh, revision, rolling: true)
    raise "Wrong initial cache revision" unless prepared == newer
    formula.selected = llvm_capture(git, "-C", fresh.to_s, "rev-parse", "--short=7", "HEAD")
    actual = llvm_verify_head_candidate(formula, fresh, revision, rolling: true)
    raise "Journal would record the old revision" unless actual == newer
    begin
      llvm_verify_head_candidate(formula, fresh, revision)
      raise "Manual review silently changed revision"
    rescue RuntimeError => error
      raise unless error.message.include?(revision) && error.message.include?(newer)
    end
    # Move official main back while the planned commit is still in the cache.
    llvm_capture(git, "-C", repo.to_s, "branch", "-m", "previous-main")
    llvm_capture(git, "-C", repo.to_s, "branch", "main", revision)
    llvm_capture(git, "-C", fresh.to_s, "checkout", "--quiet", "--detach", revision)
    begin
      llvm_verify_head_candidate(formula, fresh, newer, rolling: true)
      raise "Rewind was accepted"
    rescue RuntimeError => error
      raise unless error.message.include?("fast-forward")
    end
  end
  # Planning observes A, Homebrew fetches B, then official main advances
  # to C before verification. Keep B's exact checkout and prove C descends from B.
  Dir.mktmpdir("moving-tip-", directory) do |staging|
    moving = Pathname(staging)/"origin"
    llvm_capture(git, "init", "--quiet", "-b", "main", moving.to_s)
    llvm_capture(git, "-C", moving.to_s, "config", "uploadpack.allowFilter", "true")
    commit = ->(message) do
      File.write(moving/"source", "#{message}\n")
      llvm_capture(git, "-C", moving.to_s, "add", "source")
      llvm_capture(git, "-C", moving.to_s, "-c", "user.name=Synthetic Fixture",
                   "-c", "user.email=fixture@example.invalid", "commit", "--quiet", "-m", message)
      llvm_capture(git, "-C", moving.to_s, "rev-parse", "HEAD")
    end
    a = commit.call("A")
    Object.send(:remove_const, :LLVM_REMOTE)
    Object.const_set(:LLVM_REMOTE, "file://#{moving}")
    moving_cache = Pathname(staging)/"llvm-head--git"
    b = commit.call("B")
    llvm_prepare_head_cache(moving_cache, b)
    c = commit.call("C")
    formula.selected = llvm_capture(git, "-C", moving_cache.to_s, "rev-parse", "--short=7", "HEAD")
    actual = llvm_verify_head_candidate(formula, moving_cache, a, rolling: true)
    raise "Wrong fetched revision" unless actual == b && llvm_upstream == c
    raise "Verification moved the source checkout" unless actual == llvm_capture(git, "-C", moving_cache.to_s, "rev-parse", "HEAD")
    raise "Verification changed working tree" unless File.read(moving_cache/"source") == "B\n"
    llvm_capture(git, "-C", moving_cache.to_s, "cat-file", "-e", "#{c}^{commit}")

    # A manual review must still refuse any changed commit.
    begin
      llvm_verify_head_candidate(formula, moving_cache, a)
      raise "Manual review moved without approval"
    rescue RuntimeError => error
      raise unless error.message.end_with?("Review the new revision first.")
    end

    # Divergence at official main must stop rather than build a discarded commit.
    llvm_capture(git, "-C", moving.to_s, "reset", "--quiet", "--hard", a)
    commit.call("Unrelated branch")
    begin
      llvm_verify_head_candidate(formula, moving_cache, a, rolling: true)
      raise "Accepted a commit no longer in official main"
    rescue RuntimeError => error
      raise unless error.message.include?("official main is")
    end
  end
  Object.send(:remove_const, :LLVM_REMOTE)
  Object.const_set(:LLVM_REMOTE, "file://#{repo}")
  File.rename(repo, directory/"offline")
  original_inode = cache.stat.ino
  llvm_prepare_head_cache(cache, revision)
  raise "Existing cache was replaced" unless cache.stat.ino == original_inode

  begin
    llvm_prepare_head_cache(directory/"failed-cache", revision)
    raise "Unavailable source was accepted"
  rescue RuntimeError => error
    raise unless error.message.start_with?("git failed:")
  end
  raise "Failed download left staging files" unless Dir.children(directory).sort == ["llvm-head--git", "offline"]

  keg = Class.new do
    def to_s = "/synthetic/keg"

    protected

    def path = Pathname(to_s)
  end.new
  opt = directory/"opt"
  installer = StudioLlvmInstaller.allocate
  installer.define_singleton_method(:formula) { Struct.new(:opt_prefix).new(opt) }
  installer.link(keg)
  raise "Unexpected opt link" unless File.readlink(opt) == keg.to_s

  prefix = directory/"brew"
  Object.send(:remove_const, :HOMEBREW_PREFIX)
  Object.const_set(:HOMEBREW_PREFIX, prefix)
  Object.send(:remove_const, :HOMEBREW_CELLAR)
  Object.const_set(:HOMEBREW_CELLAR, prefix/"Cellar")
  rack = HOMEBREW_CELLAR/"llvm-head"
  new_keg, stale, referenced, aliased = %w[abcdef0 1234567 abc1234 9876543].map do |rev|
    path = rack/"HEAD-#{rev}"
    FileUtils.mkdir_p(path)
    File.write(path/"INSTALL_RECEIPT.json", JSON.generate(source: {tap: "nyamiiko/tools", spec: "head", scm_revision: rev.ljust(40,"0")}))
    path
  end
  FileUtils.mkdir_p(prefix/"opt")
  FileUtils.mkdir_p(prefix/"bin")
  if Hardware::CPU.arm?
    old_z3 = HOMEBREW_CELLAR/"z3/HEAD-abc1234"
    active_z3 = HOMEBREW_CELLAR/"z3/HEAD-def1234"
    [active_z3, old_z3].each do |z|
      FileUtils.mkdir_p(z/"lib")
      File.write(z/"INSTALL_RECEIPT.json", JSON.generate(source: {tap: "homebrew/core", spec: "head"}))
    end
    File.symlink(active_z3, prefix/"opt/z3")
    File.symlink(new_keg, prefix/"opt/llvm-head")
    FileUtils.mkdir_p([new_keg/"lib", new_keg/"bin"])
    name = "libz3.1.0.dylib"
    needed = prefix/"opt/z3/lib"/name
    library = old_z3/"lib"/name
    source = directory/"library.c"
    File.write(source, "int solver(void) { return 0; }")
    llvm_capture("/usr/bin/clang", "-dynamiclib", source.to_s, "-install_name", needed.to_s, "-o", library.to_s)
    File.write(source, "extern int solver(void); int use_solver(void) { return solver(); }")
    consumer = new_keg/"lib/libLLVM.dylib"
    llvm_capture("/usr/bin/clang", "-dynamiclib", source.to_s, library.to_s, "-o", consumer.to_s)
    File.write(source, "extern int use_solver(void); int main(void) { return use_solver(); }")
    llvm_capture("/usr/bin/clang", source.to_s, consumer.to_s, "-o", (new_keg/"bin/clang").to_s)
    # A similarly named library with a different Mach-O ID cannot fill the old ABI slot.
    wrong = active_z3/"lib/libz3.2.0.dylib"
    File.write(source, "int solver(void) { return 0; }")
    llvm_capture("/usr/bin/clang", "-dynamiclib", source.to_s, "-install_name", (prefix/"opt/z3/lib"/wrong.basename).to_s, "-o", wrong.to_s)
    File.symlink(wrong.basename, needed)
    begin
      llvm_restore_z3_runtime
      raise "Accepted the wrong ABI"
    rescue RuntimeError => error
      raise unless error.message.include?("does not provide")
    end
    File.unlink(needed)
    llvm_restore_z3_runtime
    raise "Recovery copied or substituted the library" unless File.identical?(needed, library)
    File.unlink(library)
    llvm_restore_z3_runtime
    File.unlink(needed)
    begin
      llvm_restore_z3_runtime
      raise "Accepted a missing ABI"
    rescue RuntimeError => error
      raise unless error.message.include?("No retained Homebrew Z3 library")
    end
    File.unlink(prefix/"opt/llvm-head")
  end
  File.symlink(new_keg, prefix/"opt/llvm-head")
  File.symlink(aliased, prefix/"opt/fixture-alias")
  File.binwrite(new_keg/".consumer", "\x00#{referenced}/lib/tool")
  formula = Struct.new(:rack, :candidates) do
    def eligible_kegs_for_cleanup(quiet:) = candidates.select(&:exist?)
  end.new(rack, [new_keg, stale, referenced, aliased])
  active = llvm_link(prefix/"opt/llvm-head", rack)
  llvm_prune(formula, false, active)
  raise "Incorrect LLVM cleanup" unless !stale.exist? && [new_keg, referenced, aliased].all?(&:directory?)
  File.unlink(new_keg/".consumer")
  llvm_prune(formula, false, active)
  raise "Deferred keg was not retired" if referenced.exist?
  raise "Empty prefix should permit LLVM HEAD alone" unless llvm_compatibility_unchanged?({})
  FileUtils.mkdir_p(prefix/"opt")
  File.symlink(prefix/"missing-keg", prefix/"opt/llvm")
  raise "Dangling compatibility link was treated as absence" if llvm_compatibility_unchanged?({})

  def llvm_snapshot(_step) = raise "synthetic preflight failure"
  ARGV.replace(["automatic", "llvm_head", (directory/"before.json").to_s])
  begin
    eval(driver, TOPLEVEL_BINDING, (directory/"brew-studio-llvm-worker.rb").to_s)
    raise "Worker reported success"
  rescue SystemExit => error
    raise if error.success?
  end
  reason = directory/"failure.json"
  raise "Lost worker diagnostic" unless JSON.parse(reason.read) == "synthetic preflight failure"
  raise "Preflight created a recovery journal" if (directory/"before.json").exist?
end
"""
        subprocess.run(
            [BREW, "ruby", "-e", harness, "--", str(WORKER)],
            env={
                **os.environ,
                "HOMEBREW_NO_AUTO_UPDATE": "1",
                "GIT_ALLOW_PROTOCOL": "file",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_CONFIG_COUNT": "0",
                "GIT_CONFIG_PARAMETERS": "",
            },
            check=True,
        )
