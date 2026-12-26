#include "BPSectionOrderer.h"
#include "InputSection.h"

using namespace llvm;
using namespace lld;
using namespace lld::elf;

DenseMap<const InputSectionBase *, int> elf::runBalancedPartitioning(
    Ctx &, StringRef, ArrayRef<BPCompressionSortSpec>, bool, bool, bool, bool) {
  return DenseMap<const InputSectionBase *, int>();
}
