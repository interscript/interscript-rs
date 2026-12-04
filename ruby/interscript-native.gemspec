# frozen_string_literal: true

require_relative "lib/version"

Gem::Specification.new do |spec|
  spec.name = "interscript-native"
  spec.version = InterscriptNative::VERSION
  spec.summary = "The interscript-rs engine as a native Ruby extension (magnus)"
  spec.description = "Native Ruby binding of the interscript core — the artifact Python, Node/browser and the Cloudflare worker consume as WebAssembly."
  spec.authors = ["Ronald Tse"]
  spec.email = ["ronald.tse@ribose.com"]
  spec.license = "BSD-3-Clause"
  spec.homepage = "https://github.com/interscript/interscript-rs"
  spec.required_ruby_version = ">= 3.3"
  spec.files = Dir["lib/**/*.{rb,bundle,so,dll}"] + ["README.md"]
  spec.require_paths = ["lib"]
end
