class Thinpack < Formula
  desc "Pack Node.js and TypeScript CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.9"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.9/thinpack-0.8.9-aarch64-apple-darwin.tar.gz"
      sha256 "8c05a84d3c7730015f18f3a022a16ca0ae7a1ea59bf78840dbb4e71c818cd366"
    else
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.9/thinpack-0.8.9-x86_64-apple-darwin.tar.gz"
      sha256 "8eae77113a334ee8fa8dca3c3ceb665d7c45022662ae7fa464190a9e5f17e929"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.9/thinpack-0.8.9-aarch64-unknown-linux-musl.tar.gz"
      sha256 "adae4da32d70c3cb8cb34415072e38375126994ac057f3ca46cb8d90ba98296c"
    else
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.9/thinpack-0.8.9-x86_64-unknown-linux-musl.tar.gz"
      sha256 "92e549bebb31c6d9295461e419c703d3e520cb1347a21c9467f1db941cb2e70b"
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
