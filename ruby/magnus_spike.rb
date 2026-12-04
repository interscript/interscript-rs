# Spike driver: the magnus extension on the benchmark protocol.
#
# Usage: ruby magnus_spike.rb <maps_dir> <libs_dir> <rows.jsonl>
# Prints the corpus closure load (457 maps), the golden replay (median of 3),
# and RSS samples — the same shape the site's benchmark legs report.

require "./interscript_native.bundle"
require "json"

now = -> { Process.clock_gettime(Process::CLOCK_MONOTONIC) }
rss_kb = -> {
  `ps -o rss= -p #{Process.pid}`.strip.to_i
}

maps_dir, libs_dir, rows_path = ARGV
names = Dir.children(maps_dir).select { |f| f.end_with?(".isc") }.map { |f| f.delete_suffix(".isc") }.sort

read_source = lambda do |name|
  [File.join(maps_dir, "#{name}.isc"), File.join(libs_dir, "#{name}.isc")].each do |path|
    return File.read(path, encoding: "UTF-8") if File.exist?(path)
  end
  nil
end

engine = InterscriptNative::Engine.new
load_one = lambda do |name, visiting = []|
  return true if engine.has_map?(name)
  src = read_source.call(name)
  return false if src.nil?
  deps = InterscriptNative.map_dependencies(src) rescue nil
  deps&.each_key do |dep|
    next if dep == name || visiting.include?(dep)
    load_one.call(dep, visiting + [name])
  end
  begin
    engine.load_map(name, src)
    true
  rescue StandardError => e
    warn "FAIL #{name}: #{e.message.lines.first.strip}"
    false
  end
end

puts "rss cold #{rss_kb.call}"
t0 = now.call
ok = names.count { |n| load_one.call(n) }
t_parse = (now.call - t0) * 1000.0
puts "magnus parse #{ok}/#{names.size} maps in #{t_parse.round(1)} ms"
puts "rss firstpass #{rss_kb.call}"

rows = File.readlines(rows_path, chomp: true).reject(&:empty?).map { |l| JSON.parse(l) }
rows.each do |row|
  engine.transliterate(row["map"], row["src"])
rescue StandardError
  nil
end

3.times do |run|
  matched = 0
  errors = 0
  t0 = now.call
  rows.each do |row|
    begin
      out = engine.transliterate(row["map"], row["src"])
      matched += 1 if out == row["out"]
    rescue StandardError
      errors += 1
    end
  end
  ms = (now.call - t0) * 1000.0
  puts "magnus replay #{matched}/#{rows.size} rows in #{ms.round(1)} ms (#{(rows.size / (ms / 1000)).round} rows/s)" +
       (errors.zero? ? "" : " exec_errors #{errors}")
  puts "rss steady #{rss_kb.call}" if run == 2
end
