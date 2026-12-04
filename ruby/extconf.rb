# frozen_string_literal: true

require "mkmf"
require "rb_sys/mkmf"

# The manifest is this directory's (ruby/Cargo.toml); the core it binds is
# the parent package (../Cargo.toml). Both ship in the gem, so a source
# install compiles the two crates with cargo and nothing else.
#
# With the stable ABI (rb_sys's default) the compiled library loads on any
# Ruby >= the one it was built against — which is what lets the workflow
# ship one gem per platform instead of one per Ruby version.
create_rust_makefile("interscript_native")
