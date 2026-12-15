use deno_ops::op2;

struct Unsupported;

#[op2]
fn op_unsupported_argument(value: Unsupported) -> u32 {
    let _ = value;
    0
}

fn main() {}
