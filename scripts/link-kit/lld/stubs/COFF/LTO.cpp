#include "LTO.h"
#include "COFFLinkerContext.h"
#include "InputFiles.h"
#include "lld/Common/ErrorHandler.h"

using namespace llvm;
using namespace lld;
using namespace lld::coff;

BitcodeCompiler::BitcodeCompiler(COFFLinkerContext &ctx) : ctx(ctx) {}
BitcodeCompiler::~BitcodeCompiler() = default;

void BitcodeCompiler::add(BitcodeFile &f) {
  Fatal(ctx) << toString(&f)
             << ": LLVM bitcode / LTO is disabled in this lld build";
}

void BitcodeCompiler::setBitcodeLibFuncs(ArrayRef<StringRef>) {}

std::vector<InputFile *> BitcodeCompiler::compile() { return {}; }

void BitcodeCompiler::waitForLTOCleanup() {}
