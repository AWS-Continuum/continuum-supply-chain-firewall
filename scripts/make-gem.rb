#!/usr/bin/env ruby
# frozen_string_literal: true
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0

# Usage: make-gem.rb <executable> <version> <license> <gem-platform> <out-dir>
#
# Writes a platform gem that installs one executable as the `cscf` command.
# RubyGems only puts Ruby scripts on the PATH, so exe/cscf is a launcher that
# runs the executable shipped at libexec/. The gem platform keeps RubyGems from
# installing it on a machine it wasn't built for.

require "fileutils"
require "rubygems/package"
require "tmpdir"

NAME = "continuum-supply-chain-firewall"
SUMMARY = "Continuum For Software Supply Chain blocks malicious packages at install time."
AUTHOR = "AWS Continuum"
EMAIL = "aws-continuum-open-source@amazon.com"
URL = "https://github.com/AWS-Continuum/continuum-supply-chain-firewall"
REPO_DIR = File.expand_path("..", __dir__)

LAUNCHER = <<~'RUBY'
  #!/usr/bin/env ruby
  # frozen_string_literal: true

  binary = File.expand_path("../libexec/cscf#{Gem.win_platform? ? ".exe" : ""}", __dir__)
  if Gem.win_platform?
    system(binary, *ARGV)
    exit($?.exitstatus || 1)
  else
    exec(binary, *ARGV)
  end
RUBY

executable, version, license, platform, out_dir = ARGV
abort "usage: #{$PROGRAM_NAME} <executable> <version> <license> <gem-platform> <out-dir>" unless out_dir

executable = File.expand_path(executable)
out_dir = File.expand_path(out_dir)
libexec_name = File.basename(executable)

Dir.mktmpdir do |dir|
  Dir.chdir(dir) do
    FileUtils.mkdir_p(%w[exe libexec])
    File.write("exe/cscf", LAUNCHER)
    FileUtils.chmod(0o755, "exe/cscf")
    FileUtils.cp(executable, "libexec/#{libexec_name}")
    FileUtils.chmod(0o755, "libexec/#{libexec_name}")
    %w[LICENSE NOTICE THIRD-PARTY-LICENSES].each { |file| FileUtils.cp(File.join(REPO_DIR, file), file) }

    spec = Gem::Specification.new do |s|
      s.name = NAME
      s.version = version
      s.platform = platform
      s.summary = SUMMARY
      s.description = SUMMARY
      s.authors = [AUTHOR]
      s.email = EMAIL
      s.homepage = URL
      s.metadata["source_code_uri"] = URL
      s.license = license
      s.required_ruby_version = ">= 2.7"
      s.files = ["exe/cscf", "libexec/#{libexec_name}", "LICENSE", "NOTICE", "THIRD-PARTY-LICENSES"]
      s.bindir = "exe"
      s.executables = ["cscf"]
    end

    # Gem::Package.build reports on stdout; callers read the path from there.
    gem_file = begin
      $stdout = $stderr
      Gem::Package.build(spec, true)
    ensure
      $stdout = STDOUT
    end
    FileUtils.mkdir_p(out_dir)
    FileUtils.mv(gem_file, out_dir)
    puts File.join(out_dir, File.basename(gem_file))
  end
end
