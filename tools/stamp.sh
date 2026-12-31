#!/bin/sh
# Writes the version and the checksums of the files in dist into Package.swift and dist/velvetmp3.rb, the formula for Homebrew.
# The release workflow runs it; see .github/workflows/release.yml.
set -e
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
base=https://github.com/marcoarment/velvet-mp3/releases/download/v$version
sum() { shasum -a 256 "dist/$1" | cut -d ' ' -f 1; }

framework=$(sum CVelvetMP3.xcframework.zip)
sed -e "s|url: \".*\"|url: \"$base/CVelvetMP3.xcframework.zip\"|" -e "s|checksum: \".*\"|checksum: \"$framework\"|" \
    Package.swift > dist/Package.swift
mv dist/Package.swift Package.swift

macos=$(sum velvetmp3-macos.tar.gz)
arm=$(sum velvetmp3-linux-arm64.tar.gz)
intel=$(sum velvetmp3-linux-x86_64.tar.gz)
cat > dist/velvetmp3.rb <<RUBY
# Written by tools/stamp.sh in marcoarment/velvet-mp3 for each release.
class Velvetmp3 < Formula
  desc "High-quality, public-domain MP3 encoder"
  homepage "https://github.com/marcoarment/velvet-mp3"
  version "$version"
  license any_of: ["CC0-1.0", "0BSD"]

  on_macos do
    url "$base/velvetmp3-macos.tar.gz"
    sha256 "$macos"
  end

  on_linux do
    on_arm do
      url "$base/velvetmp3-linux-arm64.tar.gz"
      sha256 "$arm"
    end
    on_intel do
      url "$base/velvetmp3-linux-x86_64.tar.gz"
      sha256 "$intel"
    end
  end

  def install
    prefix.install "bin", "lib", "include"
  end

  test do
    wav = ["RIFF", 88236, "WAVEfmt ", 16, 1, 1, 44100, 88200, 2, 16, "data", 88200].pack("a4Va8VvvVVvva4V")
    (testpath/"in.wav").binwrite(wav + ("\0" * 88200))
    system bin/"velvetmp3", "-b", "128", "in.wav", "out.mp3"
    assert_path_exists testpath/"out.mp3"
  end
end
RUBY
