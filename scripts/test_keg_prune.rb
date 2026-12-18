# frozen_string_literal: true

# brew ruby scripts/test_keg_prune.rb
require "tmpdir"
require_relative "../components/topgrade/src/studio/headsync/prune"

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
    raise unless raise_failures && path == HOMEBREW_CELLAR/"demo/1"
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
  def pkg_version = PkgVersion.parse("7")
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
  (1..7).each do |i|
    path = rack/i.to_s
    (path/".brew").mkpath
    (path/".brew/demo.rb").write("class Demo; end")
    (path/"bin").mkpath
    (path/"bin/demo").write(path.to_s)
    (path/"INSTALL_RECEIPT.json").write("{}")
  end
  opt = Formulary.opt_prefix
  opt.dirname.mkpath
  opt.make_symlink(rack/"7")
  (bin/".consumer").binwrite("binary\0#{rack}/2/lib/demo")
  (bin/"link").make_symlink("../Cellar/demo/3/bin/demo")
  (rack/"7/INSTALL_RECEIPT.json").write(JSON.generate(runtime_dependencies: [{full_name: "demo", pkg_version: "4"}]))
  (rack/"6/.brew/demo.rb").unlink
  Formulary.pinned = true
  raise if KegPrune.plan("demo")
  Formulary.pinned = false
  raise unless KegPrune.plan("demo").last.size == 5
  (bin/"rg").unlink
  begin
    KegPrune.run(["demo"], apply: true)
    raise "missing scanner accepted"
  rescue Errno::ENOENT
    raise unless rack.children.size == 7
  end
  (bin/"rg").make_symlink(rg)
  (rack/"5/bin/demo").open do
    (rack/"1/bin/shared").make_link(rack/"7/bin/demo")
    expected = KegPrune.allocated_bytes(rack/"1")
    raise unless expected.positive? && KegPrune.run(["demo"], apply: false) == expected
    raise unless rack.children.size == 7
    FormulaLock.on_lock = -> { opt.unlink; opt.make_symlink(rack/"1") }
    begin
      KegPrune.run(["demo"], apply: true)
      raise "changed active link accepted"
    rescue RuntimeError => e
      raise unless e.message.include?("activation changed") && rack.children.size == 7
    ensure
      FormulaLock.on_lock = nil
      opt.unlink
      opt.make_symlink(rack/"7")
    end
    raise unless KegPrune.run(["demo"], apply: true) == expected
    raise unless KegPrune.run(["demo"], apply: true).zero?
    raise unless rack.children.size == 6 && !(rack/"1").exist? && opt.realpath == rack/"7"
  end
  opt.unlink
  opt.make_symlink(rack/"5")
  raise if KegPrune.plan("demo")
end
puts "Homebrew old keg cleanup checks passed"
