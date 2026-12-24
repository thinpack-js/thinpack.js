class Thinpack < Formula
  desc "Pack Node.js and TypeScript CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.8"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.8/thinpack-0.8.8-aarch64-apple-darwin.tar.gz"
      sha256 "805110cd442ecba60816ddf529cea55365e5527bdfb3a642ff401b4da28b43e3"
    else
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.8/thinpack-0.8.8-x86_64-apple-darwin.tar.gz"
      sha256 "aba89e9f523671cdf57ea21e70a2a9a5e3f81e54b45f5f4511c903c8bffb4808"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.8/thinpack-0.8.8-aarch64-unknown-linux-musl.tar.gz"
      sha256 "ef7864cbc0ca6c582b1b9a3609e64f98195e96e3cde2e46aaf8e29f7d018c1d4"
    else
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.8/thinpack-0.8.8-x86_64-unknown-linux-musl.tar.gz"
      sha256 "ed236173447421e66c9990123eed9811450168535c3ba60dfb893056385c21f7"
    end
  end

  def install
    # Keep host/ and link-kit/ alongside the real executable.
    libexec.install Dir["*"]
    bin.install_symlink libexec/"thinpack"
  end

  test do
    (testpath/"hello.js").write("console.log('hello');\n")
    assert_match "thinpack", shell_output("#{bin}/thinpack --help")
  end
end
