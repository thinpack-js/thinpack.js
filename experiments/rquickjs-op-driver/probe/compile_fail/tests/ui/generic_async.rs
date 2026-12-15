use deno_ops::op2;

#[op2(async(lazy))]
async fn op_generic_async<T: Clone>(value: T) -> i32 {
    let _ = value;
    1
}

fn main() {}
