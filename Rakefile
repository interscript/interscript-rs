# frozen_string_literal: true

# The native gem's release tasks. Hand-rolled on purpose: bundler's
# gem_tasks push tags and expect a git-clean tree, while this release is
# tag-driven already and pkg/ holds the cross-built platform gems next to
# the source gem. rubygems/release-gem runs `rake release`.

require "fileutils"
require "open3"
require "rubygems"
require "rubygems/package"

GEMSPEC = "interscript-native.gemspec"

namespace :lock do
  # ruby/Cargo.lock is its own lock (the binding is not a workspace
  # member), so nothing forces it to follow Cargo.lock. Every runtime
  # dependency version the binding builds must be one the engine build
  # resolves too — a second parsanol would be a second engine.
  desc "The binding's runtime dependencies resolve to versions Cargo.lock pins"
  task :check do
    versions = lambda do |manifest|
      out, err, status = Open3.capture3(
        "cargo", "tree", "--locked", "--manifest-path", manifest, "-p", "interscript",
        "--edges", "normal", "--prefix", "none", "--format", "{p}"
      )
      abort err unless status.success?
      out.scan(/^(\S+) v(\S+)/).group_by(&:first).transform_values { |pairs| pairs.map(&:last).uniq }
    end
    root = versions.call("Cargo.toml")
    ruby = versions.call("ruby/Cargo.toml")
    drift = ruby.filter_map { |name, built| [name, built, root[name]] unless (built - root.fetch(name, [])).empty? }
    drift.each do |name, built, pinned|
      puts "#{name}: the binding builds #{built.join(", ")}, Cargo.lock pins #{Array(pinned).join(", ")}"
    end
    abort "#{drift.length} runtime dependency version(s) differ from Cargo.lock" unless drift.empty?
    puts "ruby/Cargo.lock: #{ruby.values.sum(&:length)} runtime dependency versions, all in Cargo.lock"
  end
end

desc "Build the source gem into pkg/ (the platform gems come from the cross build)"
task :build do
  FileUtils.mkdir_p("pkg")
  spec = Gem::Specification.load(File.expand_path(GEMSPEC, __dir__))
  # spec.files resolve from the repository root, wherever rake was started
  Dir.chdir(__dir__) { Gem::Package.build(spec, false, true, File.join("pkg", spec.file_name)) }
end

desc "Push the source gem and every platform gem in pkg/, all at one version"
task release: :build do
  Dir.chdir(__dir__) do
    gems = Dir["pkg/*.gem"].sort
    abort "pkg/ has no gems" if gems.empty?

    expected = Gem::Specification.load(File.expand_path(GEMSPEC, __dir__)).version.to_s
    gems.each do |path|
      version = Gem::Package.new(path).spec.version.to_s
      abort "#{path}: version #{version} is not #{expected}" unless version == expected
    end
    gems.each { |path| sh "gem push #{path}" }
  end
end

desc "Run the installed gem through the corpus dependency pair (ruby/smoke.rb)"
task :smoke do
  # The installed gem is not in the Gemfile; under `bundle exec` it must
  # be loaded outside Bundler's isolation.
  run = -> { Dir.chdir(__dir__) { sh "ruby ruby/smoke.rb" } }
  defined?(Bundler) ? Bundler.with_unbundled_env { run.call } : run.call
end
