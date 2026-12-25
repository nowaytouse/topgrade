# frozen_string_literal: true

# brew ruby scripts/test_keg_prune.rb
require "tmpdir"
require_relative "../components/topgrade/src/studio/headsync/prune"
require_relative "../components/topgrade/src/studio/headsync/cache"

rg = HOMEBREW_PREFIX/"bin/rg"
%i[Keg FormulaLock Formulary HOMEBREW_PREFIX HOMEBREW_CELLAR].each { |name| Object.send(:remove_const, name) }

class FormulaLock
  class << self
    attr_accessor :on_lock
  end

  def initialize(_name); end

  def with_lock
    self.class.on_lock&.call
    yield
  end
end

class Keg < Struct.new(:path)
  def to_s = path.to_s
  def version = PkgVersion.parse(path.basename.to_s)
  def optlinked? = path == (HOMEBREW_PREFIX/"opt/demo").realpath
  def linked? = optlinked?
  def keepme_refs = []
  def empty_installation? = !(path/"bin/demo").file?
  def tab
    Struct.new(:source, :time, :stable_version).new(
      { "tap" => "homebrew/core", "spec" => "stable" }, path.basename.to_s.to_i, version.version
    )
  end

  def uninstall(raise_failures:)
    raise unless raise_failures && path.dirname == HOMEBREW_CELLAR/"demo" && %w[1 4 5].include?(path.basename.to_s)
    FileUtils.rm_r(path)
  end
end

module Formulary
  extend self
  attr_accessor :pinned
  def resolve(_name) = self
  def latest_formula = self
  def name = "demo"
  def aliases = []
  def full_name = name
  def rack = HOMEBREW_CELLAR/name
  def opt_prefix = HOMEBREW_PREFIX/"opt"/name
  def pinned? = pinned
  def head? = false
  def compatibility_version = 3
  def pkg_version = PkgVersion.parse("10")
  def tap = Struct.new(:name).new("homebrew/core")
  def eligible_kegs_for_cleanup(quiet:) = rack.children.map { |p| Keg.new(p) }
end

Dir.mktmpdir do |root|
  HOMEBREW_PREFIX = Pathname(root).realpath
  HOMEBREW_CELLAR = HOMEBREW_PREFIX/"Cellar"
  bin = HOMEBREW_PREFIX/"bin"
  bin.mkpath
  raise "ripgrep required for cleanup test" unless rg.executable?
  (bin/"rg").make_symlink(rg)
  rack = Formulary.rack
  [1, 2, 3, 4, 5, 6, 10].each do |i|
    path = rack/i.to_s
    (path/".brew").mkpath
    (path/".brew/demo.rb").write("class Demo\n  compatibility_version 3\nend\n")
    (path/"bin").mkpath
    (path/"bin/demo").write(path.to_s)
    (path/"INSTALL_RECEIPT.json").write("{}")
  end
  opt = Formulary.opt_prefix
  opt.dirname.mkpath
  opt.make_symlink(rack/"10")
  (bin/".consumer").binwrite("binary\0#{rack}/2/lib/demo")
  (bin/"link").make_symlink("../Cellar/demo/3/bin/demo")
  (rack/"10/INSTALL_RECEIPT.json").write(JSON.generate(runtime_dependencies: [{full_name: "demo", pkg_version: "4"}]))
  (rack/"6/.brew/demo.rb").unlink
  Formulary.pinned = true
  raise if KegPrune.plan("demo")
  Formulary.pinned = false
  raise unless KegPrune.plan("demo").last.size == 5
  consumer = HOMEBREW_CELLAR/"client/1"
  consumer.mkpath
  current = opt.dirname/"client"
  current.make_symlink(consumer)
  deps = %w[1 2 3 5].map do |version|
    { "full_name" => "demo", "version" => version, "revision" => 0, "pkg_version" => version, "compatibility_version" => 3 }
  end
  # Receipt-only 1 can go. Binary, symlink and open references to 2, 3 and 5 must still win.
  (consumer/"INSTALL_RECEIPT.json").write(JSON.generate(runtime_dependencies: deps))
  expected_dep = deps.first
  satisfied = ->(dep) { KegPrune.satisfied_receipt?(dep, Formulary, rack/"1", consumer) }
  raise unless satisfied.call(expected_dep)
  raise if satisfied.call(expected_dep.merge("compatibility_version" => 2))
  raise if satisfied.call(expected_dep.except("compatibility_version"))
  raise if satisfied.call(expected_dep.merge("full_name" => "other/tap/demo"))
  raise if satisfied.call(expected_dep.merge("revision" => 1))
  current.unlink
  raise if satisfied.call(expected_dep)
  current.make_symlink(consumer)
  saved = rack/"1/.brew/demo.rb"
  saved.write("  compatibility_version 2\n")
  raise if KegPrune.compatible_keg?(Formulary, rack/"1")
  saved.write("  compatibility_version 3\n")
  (bin/"rg").unlink
  begin
    KegPrune.run(["demo"], apply: true)
    raise "missing scanner accepted"
  rescue Errno::ENOENT
    raise unless rack.children.size == 7
  end
  (bin/"rg").make_symlink(rg)
  (rack/"5/bin/demo").open do
    (rack/"1/bin/shared").make_link(rack/"10/bin/demo")
    expected = KegPrune.allocated_bytes(rack/"1")
    raise unless expected.positive? && KegPrune.run(["demo"], apply: false) == expected
    raise unless rack.children.size == 7
    FormulaLock.on_lock = -> { current.unlink }
    begin
      KegPrune.run(["demo"], apply: true)
      raise "changed consumer accepted"
    rescue RuntimeError => e
      raise unless e.message.include?("consumer changed") && rack.children.size == 7
    ensure
      FormulaLock.on_lock = nil
      current.make_symlink(consumer)
    end
    FormulaLock.on_lock = -> { opt.unlink; opt.make_symlink(rack/"1") }
    begin
      KegPrune.run(["demo"], apply: true)
      raise "changed active link accepted"
    rescue RuntimeError => e
      raise unless e.message.include?("activation changed") && rack.children.size == 7
    ensure
      FormulaLock.on_lock = nil
      opt.unlink
      opt.make_symlink(rack/"10")
    end
    raise unless KegPrune.run(["demo"], apply: true) == expected
    raise unless KegPrune.run(["demo"], apply: true).zero?
    raise unless rack.children.size == 6 && !(rack/"1").exist? && opt.realpath == rack/"10"
  end
  opt.unlink
  opt.make_symlink(rack/"5")
  raise if KegPrune.plan("demo")
  opt.unlink
  opt.make_symlink(rack/"10")
  (rack/"5/INSTALL_RECEIPT.json").write(JSON.generate(runtime_dependencies: [{full_name: "demo", pkg_version: "4"}]))
  (rack/"10/INSTALL_RECEIPT.json").write("{}")
  (rack/"4/INSTALL_RECEIPT.json").write(JSON.generate(runtime_dependencies: [{full_name: "demo", pkg_version: "5"}]))
  raise unless KegPrune.run(["demo"], apply: true).zero?
  (rack/"5/INSTALL_RECEIPT.json").write("{}")
  KegPrune.run(["demo"], apply: true)
  raise if (rack/"4").exist? || (rack/"5").exist?
end
Dir.mktmpdir do |root|
  repo = Pathname(root).realpath
  system("/usr/bin/git", "init", "-q", repo.to_s, exception: true)
  (repo/".gitignore").write("/target/\n")
  (repo/"rust-toolchain.toml").write(%([toolchain]\nchannel = "nightly"\n))
  debug = repo/"target/debug"
  debug.mkpath
  (debug.parent/".rustc_info.json").write(JSON.generate(rustc_fingerprint: 42))
  %w[.cargo-build-lock .cargo-artifact-lock .cargo-lock].each { |name| (debug/name).write("") }
  units = %w[a b c d].map do |id|
    hash = id * 16
    dir = debug/"build/demo"/hash
    (dir/"fingerprint").mkpath
    (dir/"out").mkpath
    (dir/"fingerprint/lib-demo").write("ok")
    file = dir/"fingerprint/lib-demo.json"
    file.write(JSON.generate(rustc: id == "a" ? 2 : 1, target: 1, profile: 1, features: "[]", rustflags: []))
    File.utime(0, 0, file) unless id == "a"
    (dir/"out/demo-#{hash}.d").write("demo: src/lib.rs")
    (dir/"out/libdemo-#{hash}.rlib").write("fixture")
    dir
  end
  (units[2]/"out/user-file").write("preserve")
  (debug/"incremental").mkpath
  open_paths = [(units[3]/"out/demo-#{'d' * 16}.d").to_s]
  (debug/".cargo-build-lock").open("r+") do |lock|
    lock.flock(File::LOCK_EX)
    raise unless CachePrune.project(repo, 2, open_paths, apply: true).nil?
  end
  estimate = CachePrune.project(repo, 2, open_paths, apply: false)
  raise unless estimate.positive? && units.all?(&:directory?)
  raise unless CachePrune.project(repo, 2, open_paths, apply: true) == estimate
  raise unless units.map(&:directory?) == [true, false, true, true] && (debug/"incremental").directory?
  raise unless CachePrune.project(repo, 2, open_paths, apply: true).zero?
end
Dir.mktmpdir do |root|
  Object.send(:remove_const, :HOMEBREW_CACHE)
  HOMEBREW_CACHE = Pathname(root).realpath
  Object.send(:remove_const, :DownloadLock)
  DownloadLock = FormulaLock
  downloads = HOMEBREW_CACHE/"downloads"
  downloads.mkdir
  old, busy, fresh = %w[a b c].map do |letter|
    path = downloads/"#{letter * 64}--demo.bottle.tar.gz"
    path.write("bottle")
    File.utime(0, 0, path) unless letter == "c"
    path
  end
  incomplete = downloads/"#{'d' * 64}--demo.bottle.tar.gz.incomplete"
  incomplete.write("unfinished")
  File.utime(0, 0, incomplete)
  estimate = CachePrune.downloads([busy.to_s], apply: false)
  raise unless old.file? && estimate.positive?
  raise unless CachePrune.downloads([busy.to_s], apply: true) == estimate
  raise if old.exist? || ![busy, fresh, incomplete].all?(&:file?)
end
puts "Homebrew and Cargo cleanup checks passed"
