class Thinpack < Formula
  desc "Pack Node.js CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.14"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.14/thinpack-0.8.14-aarch64-apple-darwin.tar.gz"
      sha256 "8ccca01211bf6ca9c512527dac147ecb2db2fbb38ee384bb575f4059ffeffe76"
    end

    on_intel do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.14/thinpack-0.8.14-x86_64-apple-darwin.tar.gz"
      sha256 "2ec3c8a4dfc6b08a52af6ba6e02af6ad5a32e76e848295c5c7df7577e2948224"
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
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.14/thinpack-0.8.14-aarch64-unknown-linux-gnu.tar.gz"
        sha256 "686765c8408b4ac40cd8416b728d555a599f5bb6dfb562d3ed3487ed8b91d0f8"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.14/thinpack-0.8.14-x86_64-unknown-linux-gnu.tar.gz"
        sha256 "7332996311bebf33cce99817cce019a836493a58191ec357a4614c8d124b24f4"
      end
    else
      on_arm do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.14/thinpack-0.8.14-aarch64-unknown-linux-musl.tar.gz"
        sha256 "6aec5645a3814edb779b47f7ac89a842b86adab52f4df35aa4f1be70b2afb0cf"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.14/thinpack-0.8.14-x86_64-unknown-linux-musl.tar.gz"
        sha256 "cacb84fa3fedc61591bb8fb92a05f3022208d62a32bb06d646d595914b5047c8"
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
