use deno_ops::op2;

#[op2(async(fake))]
async fn op_async_fake() -> i32 {
    1
}

fn main() {}
