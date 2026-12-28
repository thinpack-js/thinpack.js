class Thinpack < Formula
  desc "Pack Node.js CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.16"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.16/thinpack-0.8.16-aarch64-apple-darwin.tar.gz"
      sha256 "420cdf76cdcbe504707064a29cbf204339bf3d4a5798e3d05ef02bd2451bfb5b"
    end

    on_intel do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.16/thinpack-0.8.16-x86_64-apple-darwin.tar.gz"
      sha256 "0d9cc0391f515f4e14730d6b4f58b7612f5f3eb205de649ac50dbcd4a43be9a4"
    end
  end

  on_linux do
    # Prefer the GNU build when host glibc meets the kit minimum (2.36); fall back to static musl
    # on older glibc or non-glibc hosts.
    use_gnu = if defined?(OS::Linux::Glibc)
      glibc = OS::Linux::Glibc.system_version
      !glibc.nil? && !glibc.null? && glibc >= Version.new("2.36")
    else
      true
    end

    if use_gnu
      on_arm do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.16/thinpack-0.8.16-aarch64-unknown-linux-gnu.tar.gz"
        sha256 "a72b19e76f79785a42f35114263e5e474d329a9f54571f1797cd80bd4c2e2503"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.16/thinpack-0.8.16-x86_64-unknown-linux-gnu.tar.gz"
        sha256 "60a7f1b5de4f5216a8ef3191e4a44210045c2750950e2762a1d0ac33bcd76d22"
      end
    else
      on_arm do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.16/thinpack-0.8.16-aarch64-unknown-linux-musl.tar.gz"
        sha256 "08dd70c4ac02dc505d9121e07e519a62d661fcdd726d1ce87f18c0da5390bbbc"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.16/thinpack-0.8.16-x86_64-unknown-linux-musl.tar.gz"
        sha256 "0772664bcd5c932645d4b7f927b99d466d493dede1669a39870b54543fc6717a"
      end
    end
  end

  def install
    # Keep host/ and link-kit/ alongside the real executable.
    libexec.install Dir["*"]
    bin.install_symlink libexec/"thinpack"
  end

  def caveats
    on_linux do
      next unless stable&.url&.include?("-musl")

      <<~EOS
        Installed the static musl build because your system glibc is older than 2.36 (or unavailable).
        The static musl build does not support:
          - Cross-platform packing (--target)
          - Node-API native addons (.node)

        For full support, use a Linux host with glibc >= 2.36 and reinstall, or install the GNU
        release archive directly on a compatible host:
          https://github.com/thinpack-js/thinpack.js/releases/tag/v#{version}
      EOS
    end
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/thinpack --version")
  end
end
