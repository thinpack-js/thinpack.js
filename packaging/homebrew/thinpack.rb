class Thinpack < Formula
  desc "Pack Node.js and TypeScript CLIs into tiny single-file executables"
  homepage "https://thinpack.dev"
  version "0.8.10"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.10/thinpack-0.8.10-aarch64-apple-darwin.tar.gz"
      sha256 "9ee1ecdc80c1569ac9ae0e0fe889a0bf047f4c2f9cafca5a00477244d113f209"
    else
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.10/thinpack-0.8.10-x86_64-apple-darwin.tar.gz"
      sha256 "eefdee3f122d31482950276126e0e684092f5c0d4b204f1ceb3b000ef1238738"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.10/thinpack-0.8.10-aarch64-unknown-linux-musl.tar.gz"
      sha256 "f84af354bab014f08e11fbdfdfad8424026b42e515bfea38b2262186195d5500"
    else
      url "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.10/thinpack-0.8.10-x86_64-unknown-linux-musl.tar.gz"
      sha256 "4df096e982ecbec6933d4acfdf01982087a8f9dc17bc8d4df43308e0ec8250b6"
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
