use thinpack_ops::{JsErrorBox, OpDecl, op2};
use thinpack_ts_strip::{ErrorKind, strip};

pub(crate) const OPS: &[OpDecl] = &[op_module_strip_typescript_types()];

#[op2]
#[string]
fn op_module_strip_typescript_types(
    #[string] code: &str,
    #[string] filename: &str,
) -> Result<String, JsErrorBox> {
    let filename = (!filename.is_empty()).then_some(filename);
    match strip(code.to_owned(), filename) {
        Ok(output) => Ok(output),
        Err(error) => {
            let code = match error.kind() {
                ErrorKind::UnsupportedSyntax => "ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX",
                ErrorKind::Parse => "ERR_INVALID_TYPESCRIPT_SYNTAX",
            };
            Err(JsErrorBox::new("SyntaxError", error.message().to_owned())
                .with_property("code", code))
        }
    }
}
