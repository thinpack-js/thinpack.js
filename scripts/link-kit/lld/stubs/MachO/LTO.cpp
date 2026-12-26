#include "LTO.h"
#include "InputFiles.h"
#include "lld/Common/ErrorHandler.h"

using namespace lld;
using namespace lld::macho;

BitcodeCompiler::BitcodeCompiler() = default;

void BitcodeCompiler::add(BitcodeFile &f) {
  fatal(toString(&f) + ": LLVM bitcode / LTO is disabled in this lld build");
}

std::vector<ObjFile *> BitcodeCompiler::compile() { return {}; }
