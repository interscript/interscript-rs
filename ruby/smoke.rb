# frozen_string_literal: true

# The smoke test every built gem passes on its own platform before it
# ships: install the gem, run this. A dependency pair from the vendored
# corpus (two stages, a `run` directive, embedded tests) through the
# engine, with the expected output stated here — a gem that loads but
# cannot transliterate fails.
#
# Usage (from the repository root): ruby ruby/smoke.rb

require "interscript_native"

corpus = File.expand_path("../tests/corpus", __dir__)
source = ->(name) { File.read(File.join(corpus, "#{name}.isc"), encoding: "UTF-8") }

deps = InterscriptNative.map_dependencies(source.call("rs-stage-run"))
unless deps == {"rs-stage-run-dep" => "dep"}
  abort "map_dependencies: expected rs-stage-run-dep, got #{deps.inspect}"
end

engine = InterscriptNative::Engine.new
%w[rs-stage-run-dep rs-stage-run].each { |name| engine.load_map(name, source.call(name)) }

report = engine.run_map_tests("rs-stage-run")
abort "embedded tests: #{report.inspect}" unless report["passed"] > 0 && report["failed"] == 0

{"rs-stage-run" => ["xaya", "Xbyb"], "rs-stage-run-dep" => ["y", "Y"]}.each do |map, (input, expected)|
  out = engine.transliterate(map, input)
  abort "#{map}(#{input.inspect}): expected #{expected.inspect}, got #{out.inspect}" unless out == expected
end

second = engine.transliterate_stage("rs-stage-run-dep", "second", "aaa", nil)
abort "stage second: expected bbb, got #{second.inspect}" unless second == "bbb"

begin
  engine.transliterate("no-such-map", "x")
  abort "MapNotFoundError not raised"
rescue InterscriptNative::MapNotFoundError
  nil
end

puts "smoke ok: #{RUBY_PLATFORM} ruby #{RUBY_VERSION} engine #{InterscriptNative.version}"
