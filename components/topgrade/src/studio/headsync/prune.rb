# Run under the HEAD-sync lock only after the entire upgrade was verified.
require "formula_installer"
require "open3"
require "set"
require "json"
require "cleanup"
require "find"

module KegPrune
  module_function

  def identity(formula, keg)
    path = Pathname(keg.to_s)
    receipt = path/"INSTALL_RECEIPT.json"
    saved = path/".brew"/"#{formula.name}.rb"
    return unless path.dirname == formula.rack && formula.rack == HOMEBREW_CELLAR/formula.name
    return unless path.basename.to_s == keg.version.to_s && keg.version.head? == formula.head?
    return unless [path, receipt, saved].all? do |entry|
      entry.exist? && entry.realpath == entry && entry.stat.uid == Process.uid && (entry.stat.mode & 0o022).zero?
    end
    return unless receipt.file? && saved.file?

    tab = keg.tab
    source = tab.source
    return unless source["tap"] == formula.tap.name && tab.time.to_i.positive?
    if formula.head?
      sha = source["scm_revision"]
      short = keg.version.version.commit
      return unless source["spec"] == "head" && sha&.match?(/\A[a-f0-9]{40}\z/) &&
                    short&.match?(/\A[a-f0-9]{7,40}\z/) && sha.start_with?(short)
    else
      return unless source["spec"] == "stable" && tab.stable_version == keg.version.version
    end
    [path, path.stat.ino, path.stat.ctime, receipt.stat.ino, receipt.stat.ctime, saved.stat.ino, saved.stat.ctime, tab.time]
  end

  def selected(formula)
    return if Homebrew::Cleanup.skip_clean_formula?(formula) || formula.pinned? || !formula.opt_prefix.symlink?
    path = formula.opt_prefix.realpath
    return unless path.dirname == formula.rack
    active = Keg.new(path)
    return if active.empty_installation?
    return unless active.optlinked? && (active.linked? || formula.keg_only?)
    latest = formula.head? ? formula.latest_head_version : formula.pkg_version
    return unless active.version.to_s == latest.to_s

    identity(formula, active)
  end

  def plan(name)
    formula = Formulary.resolve(name).latest_formula
    return unless formula.full_name == name
    active = selected(formula)
    return unless active

    old = formula.eligible_kegs_for_cleanup(quiet: true).filter_map do |keg|
      next if keg.linked? || keg.optlinked? || !keg.keepme_refs.empty?
      snapshot = identity(formula, keg)
      next unless snapshot && snapshot.first != active.first && snapshot.last < active.last
      next unless formula.head? || keg.version < formula.pkg_version

      [snapshot.first, snapshot]
    end.to_h
    [formula, active, old] unless old.empty?
  end

  def scan(*command, success: [0])
    Open3.popen3({ "LC_ALL" => "C" }, *command) do |input, output, stderr, wait|
      input.close
      errors = Thread.new { stderr.read }
      yield output.binmode
      unless success.include?(wait.value.exitstatus) && errors.value.empty?
        raise "Incomplete #{File.basename(command.first)} reference scan: #{errors.value}"
      end
    end
  end

  def inventory
    HOMEBREW_CELLAR.glob("*/*/INSTALL_RECEIPT.json").to_h { |path| [path, path.stat.ctime] }
  end

  # Bottles can omit the compatibility version from the tab. Read only literal declarations.
  def compatible_keg?(formula, path)
    version = formula.compatibility_version
    return false unless version.is_a?(Integer) && version.positive?

    recorded = Keg.new(path).tab.source.dig("versions", "compatibility_version")
    return recorded == version unless recorded.nil?

    saved = path/".brew"/"#{formula.name}.rb"
    saved.read.scan(/^  compatibility_version (\d+)$/).flatten == [version.to_s]
  end

  def satisfied_receipt?(dep, formula, target, consumer)
    return false unless dep["full_name"] == formula.full_name && dep["compatibility_version"] == formula.compatibility_version
    return false unless dep["version"].is_a?(String) && dep["revision"].is_a?(Integer) && dep["revision"] >= 0
    return false unless dep["pkg_version"] == dep["version"] + (dep["revision"].zero? ? "" : "_#{dep["revision"]}")
    return false unless dep["pkg_version"] == target.basename.to_s && consumer.parent != target.parent

    active_consumer?(consumer)
  end

  def active_consumer?(consumer)
    opt = HOMEBREW_PREFIX/"opt"/consumer.parent.basename
    opt.symlink? && opt.realpath == consumer && !(consumer/"INSTALL_RECEIPT.json").symlink?
  rescue SystemCallError
    false
  end

  def references(plans, roots, dependencies)
    # Scan once for the entire batch, including Mach-O binaries and hidden files.
    targets = {}
    replacements = {}
    plans.each do |formula, active, old|
      prefix = "/#{formula.name}/"
      current = active.first.basename.to_s
      compatible = !formula.head? && compatible_keg?(formula, active.first)
      old.each_key do |path|
        version = path.basename.to_s
        targets[prefix + version] = path
        # Match the full active version first, so e.g. /foo/1.2_1 never pins /foo/1.2.
        targets[prefix + current] = nil if current.start_with?(version)
        replacements[path] = formula if compatible && compatible_keg?(formula, path)
      end
    end
    used = Hash.new { |hash, path| hash[path] = Set.new }
    satisfied = Hash.new { |h, path| h[path] = {} }
    before = inventory
    before.each_key do |receipt|
      Array(JSON.parse(receipt.read)["runtime_dependencies"]).each do |dep|
        name = dep.fetch("full_name").split("/").last
        version = dep["pkg_version"] || dep.fetch("version")
        target = targets["/#{name}/#{version}"]
        next unless target
        if (provider = replacements[target]) && satisfied_receipt?(dep, provider, target, receipt.parent)
          satisfied[target][receipt] = before.fetch(receipt)
          next
        end

        dependencies[target] << receipt.parent
      end
    end

    rg = HOMEBREW_PREFIX/"bin/rg"
    # A shorter installed version can be a prefix of another version.
    needles = targets.keys.sort_by { |key| -key.length }
    scan(rg.to_s, "--no-config", "--no-ignore", "--hidden", "--text", "--fixed-strings",
         "--only-matching", "--with-filename", "--null", "--no-line-number", "--color=never", "-j2",
         *needles.flat_map { |needle| ["-e", needle] }, "--", *roots, success: [0, 1]) do |out|
      while (file = out.gets("\0"))
        target = targets.fetch(out.readline.chomp)
        used[target] << :file if target && !file.start_with?("#{target}/")
      end
    end
    scan("/usr/bin/find", *roots, "-type", "l", "-print0") do |out|
      out.each_line("\0", chomp: true) do |file|
        link = File.expand_path(File.readlink(file), File.dirname(file))
        [link, File.exist?(file) ? File.realpath(file) : link].uniq.each do |dest|
          next unless dest.start_with?("#{HOMEBREW_CELLAR}/")

          target = targets[dest.delete_prefix(HOMEBREW_CELLAR.to_s).split("/", 4).take(3).join("/")]
          used[target] << :link if target && !file.start_with?("#{target}/")
        end
      end
    end
    scan("/usr/sbin/lsof", "-nP", "-Fn") do |out|
      out.each_line do |line|
        next unless line.start_with?("n#{HOMEBREW_CELLAR}/")

        target = targets[line.chomp.delete_prefix("n#{HOMEBREW_CELLAR}").split("/", 4).take(3).join("/")]
        used[target] << :open if target
      end
    end
    raise "Homebrew installation changed during reference scan" unless inventory == before
    puts "Receipt requirements met by compatible active kegs: #{satisfied.values.sum(&:size)}" unless satisfied.empty?
    [used, satisfied]
  end

  # Count allocated blocks without following links or claiming shared hard links.
  def allocated_bytes(path)
    Find.find(path.to_s, ignore_error: false).sum do |entry|
      stat = File.lstat(entry)
      stat.directory? || stat.nlink == 1 ? stat.blocks * 512 : 0
    end
  end

  def space(bytes)
    format("%.2f MiB (%d bytes)", bytes.fdiv(1024**2), bytes)
  end

  def run(names, apply:)
    plans = names.filter_map { |name| plan(name) }
    return if plans.empty?

    paths = plans.flat_map { |_, _, old| old.keys }
    puts "Checking references to #{paths.size} inactive Homebrew kegs"
    roots = [HOMEBREW_CELLAR] + %w[bin sbin opt lib libexec include share etc Frameworks var/homebrew/linked var/homebrew/pinned].map { |d| HOMEBREW_PREFIX/d }
    dependencies = Hash.new { |h, path| h[path] = Set.new }
    used, satisfied = references(plans, roots.select(&:directory?).map(&:to_s), dependencies)
    pending = paths.to_set
    count = bytes = 0
    # Only a verified removal releases its receipt edges. Cycles stay protected.
    loop do
      ready = pending.select { |path| !used.key?(path) && dependencies[path].empty? }.to_set
      break if ready.empty?

      previous = count
      plans.each do |formula, active, old|
        next unless old.keys.any? { |path| ready.include?(path) }
        FormulaLock.new(formula.name).with_lock do
          raise "Homebrew activation changed for #{formula.name}" unless selected(formula) == active
          formula.eligible_kegs_for_cleanup(quiet: true).each do |keg|
            path = Pathname(keg.to_s)
            next unless old.key?(path) && ready.include?(path)
            raise "Homebrew keg changed: #{path}" unless identity(formula, keg) == old.fetch(path)
            size = allocated_bytes(path)
            raise "Homebrew keg changed during measurement: #{path}" unless identity(formula, keg) == old.fetch(path) &&
              !keg.linked? && !keg.optlinked? && keg.keepme_refs.empty? && selected(formula) == active

            satisfied[path].each do |receipt, changed|
              unless active_consumer?(receipt.parent) && receipt.stat.ctime == changed
                raise "Homebrew consumer changed before cleanup: #{receipt.parent}"
              end
            end

            if apply
              keg.uninstall(raise_failures: true)
              raise "Homebrew cleanup verification failed: #{path}" if path.exist? || path.symlink? || selected(formula) != active
            end
            pending.delete(path)
            dependencies.each_value { |consumers| consumers.delete(path) }
            count += 1
            bytes += size
            puts "#{apply ? "Removed" : "Would remove"} #{path}: #{space(size)}"
          end
        end
      end
      break if count == previous
    end
    pending.each { |path| used[path] << :receipt unless dependencies[path].empty? }
    reasons = used.values.map { |flags| flags.to_a.sort.join("+") }.tally
    puts "Retention evidence: #{reasons.sort.to_h}" unless reasons.empty?
    puts "Homebrew cleanup: #{count} #{apply ? "removed" : "would remove"}, #{used.size} referenced or open, " \
         "#{paths.size - used.size - count} skipped. Estimated disk space: #{space(bytes)}"
    bytes
  end
end
