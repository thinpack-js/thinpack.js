use deno_ops::op2;

#[op2]
async fn op_async_without_lazy() -> i32 {
    1
}

fn main() {}
