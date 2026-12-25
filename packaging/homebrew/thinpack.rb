class Thinpack < Formula
  desc "Pack Node.js and TypeScript CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.11"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-aarch64-apple-darwin.tar.gz"
      sha256 "4dd96fb885af1fa4e6da81c5cc2c7f1d2675a615d202c67904e21a9fab0d69eb"
    end

    on_intel do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-x86_64-apple-darwin.tar.gz"
      sha256 "78515f76ffdf1ddfe499b4e660b793239e9b1300c4c27169ddbf829ba1ef8b75"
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
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-aarch64-unknown-linux-gnu.tar.gz"
        sha256 "19bca71400ebc9f88a555f51410dab2113a8df7dbefccbcf82125761b44ce24c"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-x86_64-unknown-linux-gnu.tar.gz"
        sha256 "5ca4620b028a2e8cc24942b6b4339c3d304602d66c8e6b779bffbfd50f432290"
      end
    else
      on_arm do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-aarch64-unknown-linux-musl.tar.gz"
        sha256 "9ad75c38f141a89c716c3e98c5d2ccb4d58f99d0b77201526d7c00682feb6813"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-x86_64-unknown-linux-musl.tar.gz"
        sha256 "52baa03a1c638e371aa91e3829ad9d1a344bead18f3fbd40bb23a55748acd182"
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
          - WebAssembly (WebAssembly / WAMR)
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
