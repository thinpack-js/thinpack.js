#include "LTO.h"
#include "Config.h"
#include "InputFiles.h"
#include "lld/Common/ErrorHandler.h"

using namespace llvm;
using namespace lld;
using namespace lld::elf;

BitcodeCompiler::BitcodeCompiler(Ctx &ctx) : ctx(ctx) {}
BitcodeCompiler::~BitcodeCompiler() = default;

void BitcodeCompiler::add(BitcodeFile &f) {
  Fatal(ctx) << &f << ": LLVM bitcode / LTO is disabled in this lld build";
}

void BitcodeCompiler::setBitcodeLibFuncs(ArrayRef<StringRef>) {}

SmallVector<std::unique_ptr<InputFile>, 0> BitcodeCompiler::compile() {
  return {};
}

void BitcodeCompiler::waitForLTOCleanup() {}
