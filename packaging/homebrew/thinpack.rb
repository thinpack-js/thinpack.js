class Thinpack < Formula
  desc "Pack Node.js CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.17"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-aarch64-apple-darwin.tar.gz"
      sha256 "d118a1388642789c2d2950daa5deb03694111c96d87f7e1e7a9ec5a09e978bdf"
    end

    on_intel do
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-x86_64-apple-darwin.tar.gz"
      sha256 "1d3cfa0d540ef9d6b7bcd9f7d35c325743c76433d86e61cdca2e388ef9534dc1"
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
        sha256 "7c88886446b0721217bdcfae68accafae7fcffc8424468d847aeabab297e8ef7"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-x86_64-unknown-linux-gnu.tar.gz"
        sha256 "21ed8224baf3aad6b3d3f3daeaa0bdf555d3276f8f8b0b377a310c4d4c21d4fd"
      end
    else
      on_arm do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-aarch64-unknown-linux-musl.tar.gz"
        sha256 "fdee0ce9863e32d8155c78de61d10f8588aad9157f6b23bd5d9becb343dfebb4"
      end

      on_intel do
        url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.17/thinpack-0.8.17-x86_64-unknown-linux-musl.tar.gz"
        sha256 "9a84b1c109eca7824425792e1f4e9dc0b87b6ee12afe8a6a81e37bf26de1c944"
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
