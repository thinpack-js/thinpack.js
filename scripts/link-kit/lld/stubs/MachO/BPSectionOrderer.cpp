#include "BPSectionOrderer.h"
#include "InputSection.h"

using namespace llvm;
using namespace lld;
using namespace lld::macho;

DenseMap<const InputSection *, int> macho::runBalancedPartitioning(
    StringRef, ArrayRef<BPCompressionSortSpec>, bool, bool, bool, bool) {
  return DenseMap<const InputSection *, int>();
}
