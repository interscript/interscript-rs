# frozen_string_literal: true

# The interscript-native gem: the engine as a native Ruby extension
# (the magnus binding in ruby/). A source install compiles the binding
# AND the core it wraps, so the gem ships both crates' sources and the
# workspace lock — which is why the gemspec lives at the repository root:
# a gem cannot package files above its gemspec. The precompiled platform
# gems are cross-built from this file by .github/workflows/native-gem.yml.

require_relative "ruby/lib/version"

Gem::Specification.new do |spec|
  spec.name = "interscript-native"
  spec.version = InterscriptNative::VERSION
  spec.summary = "The interscript engine as a native Ruby extension"
  spec.description = "The interscript-rs engine (the core behind the wasm module and the C ABI) as a native Ruby extension through magnus."
  spec.authors = ["Ronald Tse"]
  spec.email = ["ronald.tse@ribose.com"]
  spec.license = "BSD-3-Clause"
  spec.homepage = "https://github.com/interscript/interscript-rs"
  spec.metadata["source_code_uri"] = "https://github.com/interscript/interscript-rs"
  spec.metadata["bug_tracker_uri"] = "https://github.com/interscript/interscript-rs/issues"
  spec.metadata["cargo_crate_name"] = "interscript-native"
  spec.required_ruby_version = ">= 3.3"

  spec.files = Dir[
    "ruby/lib/**/*.rb", "ruby/src/**/*.rs", "ruby/Cargo.toml", "ruby/extconf.rb", "ruby/README.md",
    "src/**/*.rs", "Cargo.toml", "Cargo.lock", "grammar/isc.parg", "LICENSE"
  ]
  spec.require_paths = ["ruby/lib"]
  spec.extensions = ["ruby/extconf.rb"]

  # extconf.rb builds through rb_sys/mkmf; a source install resolves it
  # before compiling (the platform gems carry no dependencies).
  spec.add_dependency "rb_sys", "~> 0.9.130"
end
