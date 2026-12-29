class Thinpack < Formula
  desc "Pack Node.js CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.17"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-aarch64-apple-darwin.tar.gz"
      sha256 "5034d19cc9b75c67ae7985c501bd0ce0a43d98838651a1b69a27823d0ab3f80e"
    end

    on_intel do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-x86_64-apple-darwin.tar.gz"
      sha256 "febf1b4cd8fff3132de03c4b6e99bb927ea3c36ce018a0b30aabd2aa28e0664e"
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
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-aarch64-unknown-linux-gnu.tar.gz"
        sha256 "a4ef2974fc823016170a30277398be64b6d86d851136d2124c0f94cda93160c9"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-x86_64-unknown-linux-gnu.tar.gz"
        sha256 "a531dd3467f3ccbe5134dbbd15a4554e882b8d1dd426b1506d66caa87f93c824"
      end
    else
      on_arm do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-aarch64-unknown-linux-musl.tar.gz"
        sha256 "b9bd4b12f99bac07c113aad4ad5620b6256bf6bc28d684aa68f6e740aad81b4f"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-x86_64-unknown-linux-musl.tar.gz"
        sha256 "4fe9b2adefe51f45899f968ba12268f89601f527fe10aa33929d4d847a49b933"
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
