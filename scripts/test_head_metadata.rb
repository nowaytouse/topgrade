# frozen_string_literal: true

require_relative "../components/topgrade/src/studio/headsync/head_metadata"

def inputs(formula, version = "1.1")
  HeadMetadata.build_inputs(formula, version)
end

installed = <<~RUBY
  class Example < Formula
    url "https://example.org/v1.0/example-1.0.tar.gz"
    sha256 "#{"a" * 64}"
    head "https://github.com/example/example.git", branch: "main"

    livecheck do
      url :stable
    end

    depends_on "cmake" => :build
    def install
      system "make", "install"
    end
  end
RUBY
bottle = <<~RUBY.lines.map { |line| "  #{line}" }.join
  bottle do
    manifest_sha256 "#{"b" * 64}"
    sha256 cellar: :any_skip_relocation, arm64_example: "#{"c" * 64}"
    sha256 cellar: :any,                 arm64_linux:   "#{"e" * 64}"
  end
RUBY
updated = installed.gsub("1.0", "1.1").sub("a" * 64, "d" * 64).sub("  depends_on", "#{bottle}\n  depends_on")
expected = inputs(installed, "1.0")
raise "stable-only update rejected" unless expected && inputs(updated) == expected

[
  updated.sub("main", "other"),
  updated.sub("def install", "def install\n    check stable.version"),
  updated.sub("cmake", "meson"),
  updated.sub('"make"', '"ninja"'),
  updated.sub("  depends_on", "  patch :DATA\n  depends_on"),
  updated.sub("  depends_on", "  revision 1\n  depends_on"),
  updated.sub("  bottle do", "  bottle do\n    rebuild 1"),
  updated.sub("                 arm64_linux", "    bogus, arm64_linux"),
  updated.sub("example.org", "other.example.org"),
  updated.sub("sha256", "sha512"),
].each { |changed| raise "ignored build changes" if inputs(changed) == expected }

puts "HEAD metadata fixtures passed"
