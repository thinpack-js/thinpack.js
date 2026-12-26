#include "CallGraphSort.h"
#include "InputSection.h"

using namespace llvm;
using namespace lld;
using namespace lld::elf;

DenseMap<const InputSectionBase *, int>
elf::computeCallGraphProfileOrder(Ctx &) {
  return DenseMap<const InputSectionBase *, int>();
}
