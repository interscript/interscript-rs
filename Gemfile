# frozen_string_literal: true

source "https://rubygems.org"

# The native gem's release tooling (rubygems/release-gem runs
# `bundle exec rake release`). The gemspec is not loaded here on purpose:
# a `gemspec` line would make every `bundle install` compile the
# extension. rb_sys is pinned to the version the cross build uses;
# rake-compiler is what RbSys::ExtensionTask builds on.
gem "rake"
gem "rake-compiler"
gem "rb_sys", "~> 0.9.130"
