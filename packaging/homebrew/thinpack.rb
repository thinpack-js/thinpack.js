class Thinpack < Formula
  desc "Pack Node.js and TypeScript CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.12"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.12/thinpack-0.8.12-aarch64-apple-darwin.tar.gz"
      sha256 "fcdfc41833283975b3646167c5f01079fe3272184a8ebfed92066d59c8065b94"
    end

    on_intel do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.12/thinpack-0.8.12-x86_64-apple-darwin.tar.gz"
      sha256 "c532c69e1356370029e794a51ce87a3f755064f76fcf66783f44ebcd3fb4e8f3"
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
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.12/thinpack-0.8.12-aarch64-unknown-linux-gnu.tar.gz"
        sha256 "961077456013c9312ad1c21dbc72b181b7dbc0c98fa741e89b798d487feec2dd"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.12/thinpack-0.8.12-x86_64-unknown-linux-gnu.tar.gz"
        sha256 "7909c4c4e0838f54871d25194ab76ace0a0eed5c29cf1404c240598ec81b0cd5"
      end
    else
      on_arm do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.12/thinpack-0.8.12-aarch64-unknown-linux-musl.tar.gz"
        sha256 "9384f4fcdec8e0206ea91092116be6adb226c660834a8996ff9651ae1ae6285b"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.12/thinpack-0.8.12-x86_64-unknown-linux-musl.tar.gz"
        sha256 "170c8a59e5607a534b8e7d2d209093e2f912aa29428688c807aee820e4a65433"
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
