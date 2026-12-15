use deno_ops::op2;

#[op2]
fn op_too_many_args(
    a0: u32,
    a1: u32,
    a2: u32,
    a3: u32,
    a4: u32,
    a5: u32,
    a6: u32,
    a7: u32,
) -> u32 {
    a0 + a1 + a2 + a3 + a4 + a5 + a6 + a7
}

fn main() {}
