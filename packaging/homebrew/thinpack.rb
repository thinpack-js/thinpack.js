class Thinpack < Formula
  desc "Pack Node.js CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.13"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.13/thinpack-0.8.13-aarch64-apple-darwin.tar.gz"
      sha256 "5f424e26d2538637ce826f3ff54136fc82e1d2563bc15d896cd81c0213b10c8d"
    end

    on_intel do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.13/thinpack-0.8.13-x86_64-apple-darwin.tar.gz"
      sha256 "4553a404122c5611d8f0f11e5d5fe0849d2c2b6f694906433dc7a849839f3b59"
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
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.13/thinpack-0.8.13-aarch64-unknown-linux-gnu.tar.gz"
        sha256 "574c23ac66176adec36cfdd846e8b35fdc31b03875fe19535a56034980dff518"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.13/thinpack-0.8.13-x86_64-unknown-linux-gnu.tar.gz"
        sha256 "4dfcd64be585ed6599cb92cc1cdaedae1a393a46b519c784191594bb2a3a6a5e"
      end
    else
      on_arm do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.13/thinpack-0.8.13-aarch64-unknown-linux-musl.tar.gz"
        sha256 "576f28b30e255e90e4f37ddb51abea01bc8d965da6170b2498422d872202ad06"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.13/thinpack-0.8.13-x86_64-unknown-linux-musl.tar.gz"
        sha256 "2bf2ba0b5b3bb077a3e663732e62a1b42e001ce18daaba782b5ea3b3b0a17054"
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
