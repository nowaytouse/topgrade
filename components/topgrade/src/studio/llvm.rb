# Invoked only through the Studio engine's controlled Homebrew worker.
# Homebrew's installer owns bottle checks and builds. Studio owns the scope,
# reviewed inputs, link restoration and post-install verification.
require "digest"
require "formula_installer"
require "json"
require "open3"
require "tmpdir"

LLVM_REMOTE = "https://github.com/llvm/llvm-project.git".freeze
LLVM_REF = "refs/heads/main".freeze
LLVM_HEAD_FORMULA = "nyamiiko/tools/llvm-head".freeze
LLVM_STABLE_VERSION = /\A\d+\.\d+\.\d+(?:_\d+)?\z/
LLVM_SHA = /\A[0-9a-f]{40}\z/
LLVM_GIT_ENV = {
  "GIT_CONFIG_NOSYSTEM" => "1", "GIT_CONFIG_GLOBAL" => "/dev/null", "GIT_TERMINAL_PROMPT" => "0",
}.freeze

class StudioLlvmInstaller < FormulaInstaller
  def hold_locks
    lock
  end

  # Homebrew normally releases its locks at the end of finish. Link and Rust
  # verification, and any restoration, must happen under the same locks.
  def unlock
  end

  def release_locks
    FormulaInstaller.instance_method(:unlock).bind_call(self)
  end

  def install_dependencies(deps)
    return if deps.empty?

    raise "LLVM would change additional formulae: #{deps.map(&:name).join(", ")}"
  end

  def install_dependency(dep, _dep_formula = nil)
    raise "LLVM would change an additional formula: #{dep.name}"
  end

  # The default optlink also rewrites aliases and former names. This operation
  # owns only the explicit channel path reviewed in Studio.
  def link(keg)
    llvm_replace_link(formula.opt_prefix.to_s, keg.to_s)
  end
end

def llvm_capture(*command, env: {})
  stdout, stderr, status = Open3.capture3(env, *command, chdir: "/")
  raise "#{File.basename(command.first)} failed: #{stderr.strip}" unless status.success?

  stdout.strip
end

def llvm_path(path, type)
  stat = File.lstat(path)
  mask = type == :directory? ? 0o002 : 0o022
  unless stat.public_send(type) && File.realpath(path) == path.to_s && stat.uid == Process.uid &&
         (stat.mode & mask).zero?
    raise "Unsafe LLVM input: #{path}"
  end

  path.to_s
end

def llvm_link(path, rack)
  raise "Expected a Homebrew symlink at #{path}" unless File.symlink?(path)

  link = File.readlink(path)
  target = llvm_path(File.realpath(path), :directory?)
  raise "Unexpected LLVM keg target at #{path}" unless File.dirname(target) == rack.to_s
  raise "LLVM link changed while reading #{path}" unless File.readlink(path) == link

  {path: path.to_s, link:, target:}
end

def llvm_receipt(keg, tap, spec)
  path = llvm_path(File.join(keg, "INSTALL_RECEIPT.json"), :file?)
  data = JSON.parse(File.binread(path))
  source = data.fetch("source")
  unless source["tap"] == tap && source["spec"] == spec
    raise "Unexpected installation origin at #{keg}"
  end
  if spec == "stable" && data["poured_from_bottle"] != true
    raise "Expected an official Homebrew LLVM bottle at #{keg}"
  end

  {sha256: Digest::SHA256.file(path).hexdigest, revision: source["scm_revision"]}
end

def llvm_formula_digest(formula)
  Digest::SHA256.file(llvm_path(formula.path, :file?)).hexdigest
end

def llvm_history(formula)
  Dir.children(formula.rack).grep(/\AHEAD-/).sort
end

def llvm_upstream
  value = llvm_capture(
    "/usr/bin/git", "ls-remote", "--exit-code", "--refs", LLVM_REMOTE, LLVM_REF,
    env: LLVM_GIT_ENV
  )
  sha, ref = value.split("\t", -1)
  raise "Invalid LLVM GitHub revision" unless ref == LLVM_REF && LLVM_SHA.match?(sha)

  sha
end

def llvm_prepare_head_cache(cache, revision, rolling: false)
  return revision if File.exist?(cache) || File.symlink?(cache)

  puts "Preparing the LLVM HEAD cache from official main."
  Dir.mktmpdir("llvm-head-", llvm_path(cache.dirname, :directory?)) do |directory|
    checkout = File.join(directory, "source")
    git = "/usr/bin/git"
    # Keep the main history without fetching blobs that the build never reads.
    llvm_capture(git, "clone", "--quiet", "--no-checkout", "--filter=blob:none",
                 "--single-branch", "--no-tags", "--no-recurse-submodules", "--branch", "main",
                 "--config", "http.version=HTTP/1.1", "--", LLVM_REMOTE, checkout, env: LLVM_GIT_ENV)
    fetched = llvm_confirm_head_revision(checkout, revision, rolling:)

    llvm_capture(git, "-C", checkout, "checkout", "--quiet", "--no-recurse-submodules", "main", env: LLVM_GIT_ENV)
    raise "LLVM HEAD cache appeared during fetch" if File.exist?(cache) || File.symlink?(cache)

    File.rename(checkout, cache)
    fetched
  end
end

def llvm_confirm_head_revision(cache, revision, rolling:)
  git = "/usr/bin/git"
  fetched = llvm_capture(git, "-C", cache.to_s, "rev-parse", "--verify", "HEAD", env: LLVM_GIT_ENV)
  if fetched != revision
    change = "LLVM main changed during fetch: planned #{revision}, fetched #{fetched}"
    raise "#{change}. Review the new revision first." unless rolling

    tip = llvm_upstream
    unless system(LLVM_GIT_ENV, git, "--no-replace-objects", "-C", cache.to_s, "merge-base", "--is-ancestor", revision, fetched)
      raise "#{change}, official main is #{tip}. Could not verify a fast-forward from the planned commit."
    end
    if fetched != tip
      # A busy branch can advance from A to B to C during one fetch. Prove
      # B belongs to the observed official C without moving the build checkout
      # or asking Homebrew (whose downloader memoizes the commit) to refetch.
      llvm_capture(git, "--no-replace-objects", "-C", cache.to_s, "fetch", "--no-tags",
                   "--no-recurse-submodules", "--no-write-fetch-head", "--no-auto-maintenance",
                   "--filter=blob:none", "--", LLVM_REMOTE, tip, env: LLVM_GIT_ENV)
      unless system(LLVM_GIT_ENV, git, "--no-replace-objects", "-C", cache.to_s, "merge-base", "--is-ancestor", fetched, tip)
        raise "#{change}, official main is #{tip}. Fetched commit is not its ancestor."
      end
      unless llvm_capture(git, "-C", cache.to_s, "rev-parse", "--verify", "HEAD", env: LLVM_GIT_ENV) == fetched
        raise "LLVM source checkout changed during ancestry verification"
      end
      puts "#{change}. Verified snapshot is an ancestor of official main #{tip}; newer work is deferred."
    else
      puts "#{change}. Verified fast-forward to official main."
    end
  end
  fetched
end

def llvm_verify_head_candidate(formula, cache, revision, rolling: false)
  fetched = llvm_confirm_head_revision(cache, revision, rolling:)
  short = llvm_capture("/usr/bin/git", "-C", cache.to_s, "rev-parse", "--short=#{GitDownloadStrategy::MINIMUM_COMMIT_HASH_LENGTH}", fetched)
  formula.update_head_version
  unless formula.version.commit == short
    raise "Homebrew selected #{formula.pkg_version} for the fetched LLVM commit #{fetched}; expected HEAD-#{short}"
  end
  fetched
end

def llvm_compatibility_present?
  [HOMEBREW_CELLAR/"llvm", HOMEBREW_PREFIX/"opt/llvm", HOMEBREW_PREFIX/"var/homebrew/pinned/llvm",
   HOMEBREW_PREFIX/"var/homebrew/pinned/.llvm.topgrade-headsync-suspended"].any? do |path|
    File.lstat(path)
    true
  rescue Errno::ENOENT
    false
  end
end

def llvm_compatibility_unchanged?(snapshot)
  if snapshot[:opt]
    snapshot.values_at(:opt, :pin).all? { |link| llvm_unchanged(link) }
  else
    !llvm_compatibility_present?
  end
end

def llvm_snapshot(step)
  unless HOMEBREW_PREFIX.to_s == "/opt/homebrew" && HOMEBREW_CELLAR.to_s == "/opt/homebrew/Cellar" &&
         Hardware::CPU.arm?
    raise "Studio LLVM updates require Apple Silicon Homebrew in /opt/homebrew"
  end
  current = {schema_version: 1, step:}
  if step == "llvm_stable" || llvm_compatibility_present?
    stable = Formulary.factory("homebrew/core/llvm", :stable)
    raise "Unexpected stable LLVM build policy" unless stable.tap&.core_tap? && stable.keg_only? && !stable.fetch_defined?

    [stable.rack, stable.opt_prefix.dirname, FormulaPin.new(stable).path.dirname].each do |path|
      llvm_path(path, :directory?)
    end
    opt = llvm_link(stable.opt_prefix, stable.rack)
    pin = llvm_link(FormulaPin.new(stable).path, stable.rack)
    installed = File.basename(opt.fetch(:target))
    unless opt[:target] == pin[:target] && LLVM_STABLE_VERSION.match?(installed)
      raise "Active Homebrew LLVM and its pin must select the same stable keg"
    end
    current.merge!(opt:, pin:, stable_receipt: llvm_receipt(opt.fetch(:target), "homebrew/core", "stable"))
  end
  if step == "llvm_stable"
    current[:old_head_kegs] = llvm_history(stable)
    version = stable.pkg_version.to_s
    series = installed.split(".").first(2)
    unless LLVM_STABLE_VERSION.match?(version) && version.split(".").first(2) == series &&
           PkgVersion.parse(version) >= PkgVersion.parse(installed)
      raise "Official LLVM #{version} is outside the installed LLVM #{series.join('.')} upgrade range"
    end
    rust_opt = llvm_link(HOMEBREW_PREFIX/"opt/rust", HOMEBREW_CELLAR/"rust")
    preview_opt = HOMEBREW_PREFIX/"opt/llvm-head"
    if File.exist?(preview_opt) || File.symlink?(preview_opt)
      current[:head_opt] = llvm_link(preview_opt, HOMEBREW_CELLAR/"llvm-head")
    end
    bottle = FormulaInstaller.new(stable, force_bottle: true).send(:selected_bottle)
    unless bottle && stable.bottle_tag? && stable.pour_bottle? &&
           bottle.url.match?(%r{\Ahttps://ghcr\.io/v2/homebrew/core/llvm/blobs/sha256:[0-9a-f]{64}\z})
      raise "No compatible official LLVM #{version} bottle"
    end
    current.merge!(formula_sha256: llvm_formula_digest(stable), version:, rust_opt:, bottle: bottle.url, tag: bottle.tag.to_s)
    detail = "Official Homebrew LLVM #{installed} → #{version} (#{bottle.tag} bottle). " \
             "Verify Homebrew Rust before retiring unused LLVM kegs."
    [stable, current, detail]
  else
    head = Formulary.factory(LLVM_HEAD_FORMULA, :head)
    unless head.full_name == LLVM_HEAD_FORMULA && head.keg_only? && head.head? && head.stable.nil? &&
           head.head.url == LLVM_REMOTE && head.head.specs == {branch: "main"} &&
           !head.fetch_defined? && !head.network_access_allowed?(:build)
      raise "Unexpected preview LLVM origin or build policy"
    end
    llvm_path(head.rack, :directory?)
    head_opt = llvm_link(head.opt_prefix, head.rack)
    head_receipt = llvm_receipt(head_opt.fetch(:target), "nyamiiko/tools", "head")
    raise "Installed LLVM HEAD lacks a full Git revision" unless LLVM_SHA.match?(head_receipt[:revision].to_s)
    raise "The separate LLVM HEAD formula is pinned" if FormulaPin.new(head).pinned?

    revision = llvm_upstream
    current.merge!(formula_sha256: llvm_formula_digest(head), revision:, formula_revision: head.revision,
                   head_opt:, head_receipt:, head_kegs: llvm_history(head))
    detail = "#{LLVM_HEAD_FORMULA} #{head_receipt.fetch(:revision)} → #{revision}. " \
             "Build the official LLVM main revision in the separate keg."
    [head, current, detail]
  end
end

def llvm_unchanged(link)
  File.symlink?(link[:path]) && File.readlink(link[:path]) == link[:link] &&
    File.realpath(link[:path]) == link[:target]
end

def llvm_replace_link(path, target)
  raise "Refusing to replace a non-symlink at #{path}" if File.exist?(path) && !File.symlink?(path)

  parent = File.dirname(path)
  Dir.mktmpdir(".studio-llvm-", parent) do |directory|
    temporary = File.join(directory, "link")
    File.symlink(target, temporary)
    File.rename(temporary, path)
  end
  File.open(parent, &:fsync)
end

def llvm_restore(link, candidate)
  return if llvm_unchanged(link)

  unless File.symlink?(link[:path]) && File.readlink(link[:path]) == candidate
    raise "Unrecognized change at #{link[:path]}; preserved for manual review"
  end
  llvm_path(link[:target], :directory?)
  llvm_replace_link(link[:path], link[:link])
  raise "Could not verify restored link at #{link[:path]}" unless llvm_unchanged(link)
end

# A rolling Z3 may change its install name before bottled LLVM catches up.
# Publish only the exact library LLVM still loads, including across brew cleanup.
def llvm_restore_z3_runtime
  rack = HOMEBREW_CELLAR/"z3"
  opt = HOMEBREW_PREFIX/"opt/z3"
  active = Pathname(llvm_link(opt, rack).fetch(:target))
  llvm_receipt(active, "homebrew/core", "head")
  lib = active/"lib"
  llvm_path(lib, :directory?)
  %w[llvm llvm-head].each do |name|
    consumer = HOMEBREW_PREFIX/"opt"/name
    next unless consumer.exist? || consumer.symlink?

    keg = Pathname(llvm_link(consumer, HOMEBREW_CELLAR/name).fetch(:target))
    tap, spec = name == "llvm" ? ["homebrew/core", "stable"] : ["nyamiiko/tools", "head"]
    llvm_receipt(keg, tap, spec)
    library = (keg/"lib/libLLVM.dylib").realpath
    clang = (keg/"bin/clang").realpath
    raise "LLVM runtime escapes its keg" unless library.dirname == keg/"lib" && clang.dirname == keg/"bin"

    requested = llvm_capture("/usr/bin/otool", "-L", llvm_path(library, :file?))
    requested.lines.each do |line|
      path = line.strip.split(" (compatibility version ", 2).first
      next unless path && File.dirname(path) == (opt/"lib").to_s && /\Alibz3(?:\.\d+)+\.dylib\z/.match?(File.basename(path))

      dest = lib/File.basename(path)
      if dest.exist?
        real = dest.realpath
        unless real.dirname == lib && llvm_capture("/usr/bin/otool", "-D", real.to_s).lines.map(&:strip).drop(1) == [path]
          raise "Existing Z3 library does not provide #{path} from the active keg"
        end
        next
      end
      raise "Dangling Z3 library link at #{dest}" if dest.symlink?

      sources = rack.children.select do |k|
        k != active && /\AHEAD-[0-9a-f]+(?:_\d+)?\z/.match?(k.basename.to_s) && (k/"lib"/dest.basename).file?
      end
      source = sources.max_by { |k| (k/"INSTALL_RECEIPT.json").mtime }
      raise "No retained Homebrew Z3 library provides #{path} required by #{name}" unless source

      llvm_path(source, :directory?)
      llvm_receipt(source, "homebrew/core", "head")
      real = (source/"lib"/dest.basename).realpath
      raise "Z3 library escapes its keg" unless real.dirname == source/"lib"
      llvm_path(real, :file?)
      unless llvm_capture("/usr/bin/otool", "-D", real.to_s).lines.map(&:strip).drop(1) == [path]
        raise "Retained Z3 library does not provide #{path}"
      end
      llvm_capture("/usr/bin/lipo", real.to_s, "-verify_arch", "arm64")
      llvm_capture("/usr/bin/codesign", "--verify", real.to_s)
      File.link(real, dest)
      File.open(lib, &:fsync)
      puts "Restored #{dest.basename} for #{name} from verified Z3 #{source.basename}"
    end
    llvm_capture(llvm_path(clang, :file?), "--version")
  end
end

def llvm_verify_stable(keg, version, rust)
  installed = llvm_capture(File.join(keg, "bin/llvm-config"), "--version")
  raise "Unexpected installed LLVM version #{installed}" unless installed == version.split("_", 2).first

  llvm_capture(File.join(keg, "bin/clang"), "--version")
  raise "Homebrew Rust changed during the LLVM update" unless llvm_unchanged(rust)

  llvm_capture(File.join(rust[:target], "bin/rustc"), "--version")
  llvm_capture(File.join(rust[:target], "bin/cargo"), "--version")
end

def llvm_write_journal(path, snapshot)
  File.open(path, File::WRONLY | File::CREAT | File::EXCL, 0o600) do |file|
    file.write(JSON.pretty_generate(snapshot))
    file.flush
    file.fsync
  end
  File.open(File.dirname(path), &:fsync)
end

# Run only after activation is committed, while the installer still owns the locks.
def llvm_prune(formula, stable, active)
  raise "LLVM activation changed before cleanup" unless llvm_unchanged(active)
  links = [HOMEBREW_PREFIX/"opt", HOMEBREW_PREFIX/"var/homebrew/linked", HOMEBREW_PREFIX/"var/homebrew/pinned"]
  candidates = formula.eligible_kegs_for_cleanup(quiet: true).filter_map do |keg|
    path = Pathname(keg.to_s)
    next unless path.dirname == formula.rack && path.to_s != active[:target]
    next unless stable ? LLVM_STABLE_VERSION.match?(path.basename.to_s) : /\AHEAD-[0-9a-f]+\z/.match?(path.basename.to_s)
    next if links.any? { |dir| dir.directory? && dir.children.any? { |link| link.symlink? && link.exist? && link.realpath == path } }

    llvm_path(path, :directory?)
    receipt = llvm_receipt(path, stable ? "homebrew/core" : "nyamiiko/tools", stable ? "stable" : "head")
    next unless stable || (LLVM_SHA.match?(receipt[:revision].to_s) && receipt[:revision].start_with?(path.basename.to_s.delete_prefix("HEAD-")))
    [path, path.stat.ino, receipt]
  end
  return if candidates.empty?

  open_files = llvm_capture("/usr/sbin/lsof", "-nP", "-Fn").lines.map(&:chomp)
  candidates.each do |path, inode, receipt|
    next if open_files.any? { |line| line == "n#{path}" || line.start_with?("n#{path}/") }
    # Installed binaries, build metadata and symlinks can reference an exact Cellar path.
    other = HOMEBREW_CELLAR.children.select(&:directory?).flat_map(&:children).select { |p| p.directory? && p != path }
    unless other.empty?
      rg = HOMEBREW_PREFIX/"bin/rg"
      scanner = if rg.executable?
        [rg.to_s, "--quiet", "--text", "--hidden", "--no-ignore", "--fixed-strings"]
      else
        ["/usr/bin/grep", "-R", "-p", "-q", "-a", "-F", "-D", "skip"]
      end
      _, errors, status = Open3.capture3({ "LC_ALL" => "C" }, *scanner, "--",
                                        "/#{formula.rack.basename}/#{path.basename}/", *other.map(&:to_s))
      next if status.success?
      raise "LLVM reference scan failed: #{errors}" unless status.exitstatus == 1 && errors.empty?
      refs = llvm_capture("/usr/bin/find", *other.map(&:to_s), "-type", "l", "-print0")
      next if refs.split("\0").any? { |link| File.exist?(link) && File.realpath(link).start_with?("#{path}/") }
    end
    raise "LLVM changed during cleanup" unless llvm_unchanged(active) && llvm_path(path, :directory?) && path.stat.ino == inode &&
      llvm_receipt(path, stable ? "homebrew/core" : "nyamiiko/tools", stable ? "stable" : "head") == receipt
    FileUtils.remove_entry_secure(path.to_s)
    puts "Removed inactive LLVM keg #{path}"
  end
end

def llvm_run(formula, snapshot, journal, rolling: false)
  stable = snapshot[:step] == "llvm_stable"
  active = stable ? snapshot[:opt] : snapshot[:head_opt]
  version = stable ? snapshot[:version] : snapshot[:revision]
  if stable ? File.basename(active[:target]) == version : snapshot[:head_receipt][:revision] == version
    if stable
      llvm_verify_stable(active[:target], version, snapshot.fetch(:rust_opt))
    else
      llvm_capture(File.join(active[:target], "bin/clang"), "--version")
      llvm_capture(File.join(active[:target], "bin/llvm-config"), "--version")
    end
    puts "LLVM is already current at #{version}."
    installer = StudioLlvmInstaller.new(formula)
    installer.hold_locks
    begin
      llvm_prune(formula, stable, active)
    ensure
      installer.release_locks
    end
    return
  end

  installer = StudioLlvmInstaller.new(formula, force_bottle: stable, link_keg: false,
                                               installed_on_request: true, show_header: true, verbose: true)
  installer.hold_locks
  journal_written = false
  candidate_path = nil
  begin
    protected_links = snapshot.values_at(:head_opt, :rust_opt).compact
    unless llvm_compatibility_unchanged?(snapshot) && protected_links.all? { |link| llvm_unchanged(link) } &&
           llvm_formula_digest(formula) == snapshot[:formula_sha256]
      raise "LLVM formula or active keg changed while acquiring Homebrew locks"
    end
    if stable && !installer.pour_bottle?
      raise "LLVM stable requires an official bottle"
    end
    if stable
      bottle = installer.send(:selected_bottle)
      unless bottle&.url == snapshot[:bottle] && bottle.compatible_locations?
        raise "Cannot verify a compatible official LLVM bottle for the reviewed formula"
      end
    end
    installer.prelude
    missing = installer.compute_dependencies(use_cache: false)
    raise "LLVM requires other Homebrew changes: #{missing.map(&:name).join(", ")}" unless missing.empty?

    if stable && File.exist?(formula.prefix)
      raise "Candidate LLVM keg already exists at #{formula.prefix}; retaining it"
    end
    cache = formula.head.downloader.cached_location unless stable
    prepared = llvm_prepare_head_cache(cache, version, rolling:) unless stable
    installer.fetch
    unless stable
      # The cache preparation and Homebrew fetch may each see newer commits.
      # Each automatic advance must prove ancestry from the previous snapshot.
      version = llvm_verify_head_candidate(formula, cache, prepared, rolling:)
      snapshot[:revision] = version
    end
    raise "LLVM candidate already exists at #{formula.prefix}; retaining it" if File.exist?(formula.prefix)
    candidate_path = formula.prefix.to_s
    raise "LLVM formula changed during fetch" unless llvm_formula_digest(formula) == snapshot[:formula_sha256]
    llvm_write_journal(journal, snapshot)
    journal_written = true
    installer.install
    installer.finish
    candidate = llvm_link(formula.opt_prefix, formula.rack)
    unless candidate[:target] == candidate_path && candidate[:target] != active[:target]
      raise "Homebrew did not activate the expected LLVM keg"
    end
    if stable
      llvm_receipt(candidate[:target], "homebrew/core", "stable")
      llvm_verify_stable(candidate[:target], version, snapshot.fetch(:rust_opt))
      if snapshot[:head_opt] && !llvm_unchanged(snapshot[:head_opt])
        raise "Separate LLVM HEAD changed during the stable update"
      end
      raise "LLVM pin changed during the stable update" unless llvm_unchanged(snapshot[:pin])

      llvm_replace_link(snapshot[:pin][:path], candidate[:target])
      raise "New LLVM pin readback failed" unless File.realpath(snapshot[:pin][:path]) == candidate[:target]
    else
      receipt = llvm_receipt(candidate[:target], "nyamiiko/tools", "head")
      raise "Installed LLVM HEAD differs from the reviewed commit" unless receipt[:revision] == version
      unless llvm_compatibility_unchanged?(snapshot)
        raise "Homebrew compatibility LLVM changed during the rolling update"
      end
      llvm_capture(File.join(candidate[:target], "bin/clang"), "--version")
      llvm_capture(File.join(candidate[:target], "bin/llvm-config"), "--version")
    end
    raise "Previous LLVM keg disappeared" unless File.directory?(active[:target])
    snapshot.fetch(stable ? :old_head_kegs : :head_kegs).each do |name|
      raise "An earlier LLVM HEAD keg disappeared: #{name}" unless File.directory?(formula.rack/name)
    end
    llvm_write_journal(journal + ".done", {verified: candidate_path})
    puts "Verified LLVM #{version} at #{candidate[:target]}."
  rescue Exception => error
    if journal_written
      links = stable ? [snapshot[:opt], snapshot[:pin]] : [snapshot[:head_opt]]
      failures = links.filter_map do |link|
        llvm_restore(link, candidate_path)
        nil
      rescue StandardError => restore_error
        restore_error.message
      end
      unless failures.empty?
        raise "#{error.message}\nLLVM restoration incomplete. Previous links saved at #{journal}. #{failures.join("; ")}"
      end
      llvm_write_journal(journal + ".done", {restored: true, error: error.message.lines.first.to_s.strip[0, 512]})
      warn "Restored the previous LLVM links."
    end
    raise
  else
    llvm_prune(formula, stable, candidate)
  ensure
    installer.release_locks
  end
end

$stdout.sync = true
$stderr.sync = true
action, step, approved_digest, journal = ARGV
unless %w[llvm_stable llvm_head].include?(step)
  abort "Invalid LLVM update channel"
end
begin
  if action == "restore-z3-runtime" && step == "llvm_stable"
    FormulaLock.new("z3").with_lock do
      FormulaLock.new("llvm").with_lock do
        FormulaLock.new("llvm-head").with_lock { llvm_restore_z3_runtime }
      end
    end
    exit
  end
  formula, snapshot, detail = llvm_snapshot(step)
  digest = Digest::SHA256.hexdigest(JSON.generate(snapshot))
  case action
  when "plan"
    puts JSON.generate(digest:, detail:)
  when "run"
    abort "LLVM review is stale. Review the current version and source again." unless digest == approved_digest
    llvm_run(formula, snapshot, journal)
  when "automatic"
    llvm_run(formula, snapshot, approved_digest, rolling: step == "llvm_head")
  else
    abort "Invalid LLVM operation"
  end
rescue StandardError => error
  if action == "automatic" && step == "llvm_head"
    begin
      llvm_write_journal(File.join(__dir__, "failure.json"), error.message.lines.first.to_s.strip[0, 512])
    rescue SystemCallError => diagnostic_error
      warn "Could not record LLVM diagnostic: #{diagnostic_error.message}"
    end
  end
  abort "LLVM #{step.delete_prefix("llvm_")}: #{error.message}"
end
