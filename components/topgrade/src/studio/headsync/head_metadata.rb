# Read-only probe for a bare "HEAD" from brew outdated. A stable release
# bump can mark a HEAD keg stale even when brew upgrade has no new commit.
require "json"
require "open3"

module HeadMetadata
  # Only accept literal release URLs, checksums and generated bottle data.
  # Never evaluate the saved formula or discard arbitrary Ruby blocks.
  def self.build_inputs(text, version)
    return unless version.match?(/\A\d+(?:\.\d+)+\z/)
    return if text.gsub(/^    url :stable$/, "").match?(/\bstable\b/)

    release = /^  url "(https:\/\/[\w.\/+-]+)"\n  sha256 "[0-9a-f]{64}"$/
    url = text[release, 1]
    return unless url&.include?(version) && text.scan(release).one?

    # Homebrew pads the cellar field to align platform names across bottle rows.
    bottle = /^  bottle do\n(?:    (?:manifest_sha256 |sha256 (?:cellar: :\w+, +)?\w+: +)"[a-f0-9]{64}"\n)+  end\n\n/
    text.sub(release) { url.gsub(version, "<stable>") }.sub(bottle, "")
  end

  def self.check(formula)
    return unless formula.tap&.name == "homebrew/core" && formula.head? && !formula.pinned?
    return unless formula.opt_prefix.symlink? && !formula.keg_only?

    path = formula.opt_prefix.realpath
    return unless path.dirname == formula.rack && path.basename.to_s == formula.latest_head_version.to_s

    keg = Keg.new(path)
    tab = keg.tab
    return unless keg.linked? && keg.optlinked? && tab.source["tap"] == formula.tap.name && tab.source["spec"] == "head"
    return unless tab.version_scheme == formula.version_scheme && tab.stable_version && formula.stable
    return unless tab.stable_version < formula.stable.version

    sha = tab.source["scm_revision"]
    return unless sha&.match?(/\A[a-f0-9]{40}\z/) && keg.version.head? &&
                  sha.start_with?(keg.version.version.commit) && keg.version.revision == formula.revision

    old = build_inputs((path/".brew"/"#{formula.name}.rb").read, tab.stable_version.to_s)
    return unless old && old == build_inputs(formula.path.read, formula.stable.version.to_s)

    # Check the full remote revision, even if Brew only knows a short hash.
    head = formula.head
    branch = head.specs[:branch]
    return unless head.url.match?(%r{\Ahttps://github\.com/[\w.-]+/[\w.-]+\.git\z}) &&
                  branch.is_a?(String) && branch.match?(%r{\A[\w./-]+\z})
    return unless formula.latest_head_pkg_version(fetch_head: true).to_s == keg.version.to_s

    ref = "refs/heads/#{branch}"
    out, _, status = Open3.capture3({ "GIT_TERMINAL_PROMPT" => "0" }, "git", "ls-remote", "--exit-code", head.url, ref)
    raise "Cannot verify HEAD for #{formula.name} (#{status})" unless status.success?
    return unless out.chomp == "#{sha}\t#{ref}" && formula.opt_prefix.realpath == path && keg.linked? && !formula.pinned?

    { name: formula.full_name, active: keg.version.to_s, revision: sha,
      installed_stable: tab.stable_version.to_s, current_stable: formula.stable.version.to_s }
  end
end
