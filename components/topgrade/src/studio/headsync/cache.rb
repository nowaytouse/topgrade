# Invoked through brew ruby by the managed macOS profile.
require "lock_file/download_lock"

module CachePrune
  module_function

  require "tmpdir"
  require "json"

  def probe(cargo)
    Dir.mktmpdir("cargo-probe") do |d|
      root = Pathname(d)
      (root/"Cargo.toml").write(%([package]\nname = "cleanup_probe"\nversion = "0.0.0"\nedition = "2024"\n))
      (root/"src").mkdir
      (root/"src/lib.rs").write("")
      env = { "CARGO_TARGET_DIR" => d+"/target", "CARGO_BUILD_BUILD_DIR" => d+"/target", "RUSTC_WRAPPER" => nil, "RUSTC_WORKSPACE_WRAPPER" => nil }
      system(env, cargo.to_s, "+nightly", "check", "--offline", "--quiet", chdir: d, exception: true)
      files = root.glob("target/**/lib-cleanup_probe.json", File::FNM_DOTMATCH)
      raise "Missing Cargo compiler fingerprint" unless files.one?
      JSON.parse(files.first.read).fetch("rustc")
    end
  end

  def owned?(path)
    path.realpath == path && path.stat.uid == Process.uid && (path.stat.mode & 0o022).zero?
  end

  def unit(dir)
    return unless dir.basename.to_s.match?(/\A[0-9a-f]{16}\z/) && dir.directory? && owned?(dir)
    return unless dir.children.map { |p| p.basename.to_s }.sort == %w[fingerprint out]

    fp = dir/"fingerprint"
    out = dir/"out"
    return unless [fp, out].all? { |p| p.directory? && owned?(p) }
    files = fp.children
    json = files.select { |p| p.extname == ".json" }
    return unless json.one?
    key = json.first.basename(".json").to_s
    return unless key.match?(/\A(?:lib|test-lib|test-bin)-[\w-]+\z/) && (fp/key).file?
    return unless files.all? { |p| [key, "#{key}.json", "#{key}.timestamp", "dep-#{key}", "output-#{key}"].include?(p.basename.to_s) }

    outputs = out.children
    return unless outputs.any? { |p| p.extname != ".d" && p.stat.size.positive? }
    return unless outputs.all? { |p| p.basename.to_s.match?(/\A[\w-]+-#{dir.basename}(?:\.(?:rlib|rmeta|d|dylib|[\w.-]+\.rcgu\.o))?\z/) }
    return unless (files + outputs).all? { |p| p.file? && !p.symlink? && p.stat.nlink == 1 && p.stat.uid == Process.uid }

    info = JSON.parse(json.first.read)
    # Cargo's path hash can change across toolchains. Compare the actual source instead.
    dep = outputs.find { |p| p.extname == ".d" }
    return unless dep
    source = dep.binread(4096).partition(": ").last.split(/\s+/, 2).first
    return unless source&.end_with?(".rs")
    signature = [key, source, *info.values_at("target", "profile", "features", "rustflags")]
    return if signature.include?(nil) || !info["rustc"].is_a?(Integer)
    [signature, info["rustc"], json.first.mtime, dir]
  rescue JSON::ParserError
    nil
  end

  def project(repo, current, open_paths, apply:)
    debug = repo/"target/debug"
    locks = []
    return unless debug.directory? && owned?(debug) && (repo/"rust-toolchain.toml").file?
    return unless (repo/"rust-toolchain.toml").read.match?(/^channel\s*=\s*"nightly"\s*$/)
    marker = debug.parent/".rustc_info.json"
    return unless marker.file? && owned?(marker) && marker.size < 1024 * 1024
    return unless JSON.parse(marker.read)["rustc_fingerprint"].is_a?(Integer)
    git = ["/usr/bin/git", "-C", repo.to_s, "-c", "core.fsmonitor=false"]
    return unless system(*git, "check-ignore", "-q", "target/debug/build")
    tracked, status = Open3.capture2(*git, "ls-files", "--", "target/debug/build")
    return unless status.success? && tracked.empty?
    return unless (debug/"build").directory? && owned?(debug/"build")
    %w[.cargo-build-lock .cargo-artifact-lock .cargo-lock].each do |name|
      path = debug/name
      next if name == ".cargo-artifact-lock" && !path.exist? && !path.symlink?
      return unless path.file? && owned?(path)
      locks << File.open(path, File::RDWR | File::NOFOLLOW)
      unless locks.last.flock(File::LOCK_EX | File::LOCK_NB)
        puts "Skipping busy Cargo cache: #{repo.basename}"
        return
      end
    end
    count = bytes = 0
    (debug/"build").children.each do |crate|
      next unless crate.directory? && owned?(crate)
      units = crate.children.filter_map { |dir| unit(dir) }
      units.group_by(&:first).each_value do |group|
        newest = group.select { |_, compiler,| compiler == current }.map { |u| u[2] }.max
        next unless newest
        group.each do |signature, compiler, time, dir|
          next unless compiler != current && time < newest && time < Time.now - 2 * 86400
          next if open_paths.any? { |p| p == dir.to_s || p.start_with?("#{dir}/") }
          size = KegPrune.allocated_bytes(dir)
          if apply
            raise "Cargo unit changed before removal" unless unit(dir) == [signature, compiler, time, dir]
            FileUtils.remove_entry_secure(dir.to_s)
          end
          bytes += size
          count += 1
        end
      end
    end
    puts "Cargo #{repo.basename}: #{count} superseded debug units, #{KegPrune.space(bytes)}"
    bytes
  ensure
    locks.each(&:close)
  end

  def downloads(open_paths, apply:)
    root = HOMEBREW_CACHE/"downloads"
    return 0 unless root.directory? && owned?(root)
    cleanup = Homebrew::Cleanup.new(dry_run: true)
    links = cleanup.cache_files.select { |e| e[:path].symlink? && e[:path].file? }.group_by { |e| e[:path].realpath }
    count = bytes = 0
    root.children.each do |file|
      next unless file.basename.to_s.match?(/\A[0-9a-f]{64}--.+\.bottle(?:\.\d+)?\.tar\.gz\z/)
      next unless file.file? && owned?(file) && file.stat.nlink == 1 && file.mtime < Time.now - 7 * 86400
      next if open_paths.include?(file.to_s)
      snapshot = [file.stat.ino, file.stat.ctime]
      refs = links.fetch(file, [])
      next unless refs.empty? ? file.mtime < Time.now - 30 * 86400 :
        refs.all? { |e| e[:path].dirname == HOMEBREW_CACHE && Homebrew::Cleanup.stale?(e) }
      DownloadLock.new(file).with_lock do
        next unless file.file? && owned?(file) && [file.stat.ino, file.stat.ctime] == snapshot
        next unless refs.all? { |e| e[:path].symlink? && e[:path].realpath == file }
        size = file.stat.blocks * 512
        if apply
          refs.each { |e| e[:path].unlink }
          file.unlink
        end
        bytes += size
        count += 1
      end
    rescue OperationInProgressError
      next
    end
    puts "Homebrew bottle cache: #{count} obsolete downloads, #{KegPrune.space(bytes)}"
    bytes
  end

  def run(repos, apply:)
    open_paths = Set.new
    KegPrune.scan("/usr/sbin/lsof", "-nP", "-Fn") do |out|
      out.each_line do |line|
        next unless line.start_with?("n/") && (line.include?("/target/debug/") || line.include?("/downloads/"))
        open_paths << line.chomp.delete_prefix("n")
      end
    end
    bytes = downloads(open_paths, apply:)
    cargo = Pathname(Dir.home)/".cargo/bin/cargo"
    if cargo.executable? && !repos.empty?
      current = probe(cargo)
      repos.each do |repo|
        size = project(Pathname(repo), current, open_paths, apply:)
        puts "No eligible Cargo cache: #{File.basename(repo)}" if size.nil?
        bytes += size.to_i
      end
    end
    puts "Cache cleanup #{apply ? "removed" : "would remove"} an estimated #{KegPrune.space(bytes)}"
  end
end
