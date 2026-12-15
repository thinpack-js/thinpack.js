use deno_ops::op2;

#[op2]
fn op_nested_result() -> Result<Result<i32, ()>, ()> {
    Ok(Ok(1))
}

fn main() {}
