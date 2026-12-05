from pathlib import Path
import sys


def generate(root):
    modules = root / "modules"
    modules.mkdir(exist_ok=True)
    for index in range(1, 64):
        children = [] if index >= 32 else [2 * index, 2 * index + 1]
        cjs_sum = " + ".join([str(index), *(f'require("./{child}.cjs")' for child in children)])
        (modules / f"{index}.cjs").write_text(f"module.exports = {cjs_sum};\n", encoding="utf-8")
        imports = "".join(f'import child{child} from "./{child}.mjs";\n' for child in children)
        esm_sum = " + ".join([str(index), *(f"child{child}" for child in children)])
        (modules / f"{index}.mjs").write_text(f"{imports}export default {esm_sum};\n", encoding="utf-8")
    (root / "fs-input.txt").write_bytes(b"thinpack benchmark input\n" * 256)


if __name__ == "__main__":
    generate(Path(sys.argv[1]))
