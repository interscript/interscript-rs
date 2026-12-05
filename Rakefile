# frozen_string_literal: true

# The native gem's release tasks. Hand-rolled on purpose: bundler's
# gem_tasks push tags and expect a git-clean tree, while this release is
# tag-driven already and pkg/ holds the cross-built platform gems next to
# the source gem. rubygems/release-gem runs `rake release`.

require "fileutils"
require "rubygems"
require "rubygems/package"

GEMSPEC = "interscript-native.gemspec"
SPEC = Gem::Specification.load(File.expand_path(GEMSPEC, __dir__))

# The cross build runs `rake native:<platform>` inside the container
# (rb-sys-dock); RbSys::ExtensionTask defines those tasks and packages
# the platform gem. It finds the crate through `cargo metadata` at the
# repository root, which is why ruby/ is a workspace member. Without
# cargo (the release job) the tasks are simply not defined.
cargo_on_path = ENV["PATH"].split(File::PATH_SEPARATOR).any? { |dir| File.executable?(File.join(dir, "cargo")) }
if cargo_on_path
  require "rb_sys/extensiontask"

  # Inside the cross build (rb-sys-dock sets RUBY_TARGET) only the target's
  # tasks may exist. rake-compiler defines the host's compile and native
  # tasks as well, and with a single Ruby version the host binary path is
  # the target's: the platform gem's dependency on ruby/lib/<binary> then
  # resolves to a compile with the host's linker, which cannot link every
  # target. Left undefined, that dependency falls to the target's copy.
  ENV["RAKE_EXTENSION_TASK_NO_NATIVE"] = "true" if ENV["RUBY_TARGET"]

  class TargetExtensionTask < RbSys::ExtensionTask
    def define_compile_tasks(for_platform = nil, ruby_ver = RUBY_VERSION)
      super unless for_platform.nil? && ENV["RUBY_TARGET"]
    end
  end

  TargetExtensionTask.new("interscript-native", SPEC) do |ext|
    ext.lib_dir = "ruby/lib" # require "interscript_native" goes through the gemspec's require_paths
    # rake-compiler narrows a platform gem to the Ruby minors it was built
    # against. The binding is on Ruby's stable API (magnus), so the one
    # binary serves every later Ruby: keep the gemspec's own floor. The
    # grammar source is only needed to build, which the platform gem cannot.
    ext.cross_compiling do |gemspec|
      gemspec.required_ruby_version = SPEC.required_ruby_version
      gemspec.files.reject! { |path| path.end_with?(".parg") }
    end
  end
end

desc "Build the source gem into pkg/ (the platform gems come from the cross build)"
task :build do
  FileUtils.mkdir_p("pkg")
  spec = SPEC
  # spec.files resolve from the repository root, wherever rake was started
  Dir.chdir(__dir__) { Gem::Package.build(spec, false, true, File.join("pkg", spec.file_name)) }
end

desc "Push the source gem and every platform gem in pkg/, all at one version"
task release: :build do
  Dir.chdir(__dir__) do
    gems = Dir["pkg/*.gem"].sort
    abort "pkg/ has no gems" if gems.empty?

    expected = SPEC.version.to_s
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
