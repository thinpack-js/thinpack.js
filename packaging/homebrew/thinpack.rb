class Thinpack < Formula
  desc "Pack Node.js and TypeScript CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.11"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-aarch64-apple-darwin.tar.gz"
      sha256 "4dd96fb885af1fa4e6da81c5cc2c7f1d2675a615d202c67904e21a9fab0d69eb"
    else
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-x86_64-apple-darwin.tar.gz"
      sha256 "78515f76ffdf1ddfe499b4e660b793239e9b1300c4c27169ddbf829ba1ef8b75"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-aarch64-unknown-linux-musl.tar.gz"
      sha256 "9ad75c38f141a89c716c3e98c5d2ccb4d58f99d0b77201526d7c00682feb6813"
    else
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/thinpack-0.8.11-x86_64-unknown-linux-musl.tar.gz"
      sha256 "52baa03a1c638e371aa91e3829ad9d1a344bead18f3fbd40bb23a55748acd182"
    end
  end

  def install
    # Keep host/ and link-kit/ alongside the real executable.
    libexec.install Dir["*"]
    bin.install_symlink libexec/"thinpack"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/thinpack --version")
  end
end
