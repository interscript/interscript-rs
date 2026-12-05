# frozen_string_literal: true

# The platform gems carry one binary per Ruby minor (ruby/lib/<minor>/).
# A binary built against Ruby 3.3 loaded on 3.4 but failed on 4.0 (and on
# 3.4 under Windows), so each minor gets its own. A source install has a
# single binary, in the gem's extension directory; `rake compile` puts one
# beside this file.
dlext = RbConfig::CONFIG["DLEXT"]

binary = [
  File.join(__dir__, RUBY_VERSION[/\d+\.\d+/], "interscript_native.#{dlext}"),
  Gem.loaded_specs["interscript-native"]&.extension_dir&.then { |dir| File.join(dir, "interscript_native.#{dlext}") },
  File.join(__dir__, "interscript_native.#{dlext}")
].find { |path| path && File.exist?(path) }

unless binary
  raise LoadError, "interscript-native has no interscript_native.#{dlext} for Ruby #{RUBY_VERSION} on #{RUBY_PLATFORM}"
end

require File.expand_path(binary)
