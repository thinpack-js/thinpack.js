//! The loader's structured errors: a JavaScript `Error` with a `code` property
//! and, where one exists, the URL or path the failure names.

use std::borrow::Cow;
use std::fmt;

use thinpack_engine::JsError;
use thinpack_ops::{JsErrorBox, JsErrorClass};

#[derive(Debug)]
pub(crate) struct LoaderError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) url: Option<String>,
}

impl LoaderError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            url: None,
        }
    }
}

impl fmt::Display for LoaderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for LoaderError {}

impl JsErrorClass for LoaderError {
    fn class(&self) -> Cow<'static, str> {
        "Error".into()
    }

    fn message(&self) -> Cow<'static, str> {
        self.message.clone().into()
    }

    fn additional_properties(&self) -> Vec<(String, String)> {
        let mut properties = vec![("code".to_owned(), self.code.to_owned())];
        if let Some(url) = &self.url {
            properties.push(("url".to_owned(), url.clone()));
        }
        properties
    }
}

impl From<LoaderError> for JsError {
    fn from(error: LoaderError) -> Self {
        let mut js_error = Self::generic(error.message).with_code(error.code);
        if let Some(url) = error.url {
            js_error = js_error.with_property("url", url);
        }
        js_error
    }
}

#[cfg(feature = "esm-hooks")]
mod hooks {
    use std::borrow::Cow;
    use std::fmt;

    use thinpack_engine::JsError;
    use thinpack_ops::JsErrorClass;

    /// A failure raised by an ESM loader hook, in the fields a rebuilt `Error` needs.
    ///
    /// The hook runs in another isolate, so the error crosses the loader bridge as data
    /// instead of a live exception. Node hands a hook's failure to the app as it was
    /// thrown, so keep the class, message, `code` and stack.
    #[derive(Clone, Debug)]
    pub(crate) struct HookError {
        pub(crate) class: String,
        pub(crate) message: String,
        pub(crate) code: Option<String>,
        pub(crate) stack: Option<String>,
    }

    impl HookError {
        pub(crate) fn new(class: &str, message: impl Into<String>) -> Self {
            Self {
                class: class.to_owned(),
                message: message.into(),
                code: None,
                stack: None,
            }
        }

        /// Builds a hook failure from a structured [`JsError`].
        pub(crate) fn from_js_error(error: &JsError) -> Self {
            let code = error
                .code
                .clone()
                .or_else(|| error.property("code").map(str::to_owned));
            let stack = error
                .stack
                .clone()
                .or_else(|| error.property("stack").map(str::to_owned));
            let class = if error.name.is_empty() {
                "Error".to_owned()
            } else {
                error.name.clone()
            };
            Self {
                class,
                message: error.message.clone(),
                code,
                stack,
            }
        }

        /// Encodes the failure for the JS side of the bridge, which rebuilds the error
        /// with the class, message, `code` and stack the hook threw.
        pub(crate) fn encode(&self) -> String {
            format!(
                "err\0{}\0{}\0{}\0{}",
                self.class,
                self.message,
                self.code.as_deref().unwrap_or_default(),
                self.stack.as_deref().unwrap_or_default(),
            )
        }
    }

    impl fmt::Display for HookError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str(&self.message)
        }
    }

    impl std::error::Error for HookError {}

    impl JsErrorClass for HookError {
        fn class(&self) -> Cow<'static, str> {
            Cow::Owned(self.class.clone())
        }

        fn message(&self) -> Cow<'static, str> {
            Cow::Owned(self.message.clone())
        }

        fn additional_properties(&self) -> Vec<(String, String)> {
            let mut properties = Vec::new();
            if let Some(code) = &self.code {
                properties.push(("code".to_owned(), code.clone()));
            }
            if let Some(stack) = &self.stack {
                properties.push(("stack".to_owned(), stack.clone()));
            }
            properties
        }
    }

    impl From<HookError> for JsError {
        fn from(error: HookError) -> Self {
            let name = if error.class.is_empty() {
                "Error".to_owned()
            } else {
                error.class
            };
            let mut js_error = Self::new(name, error.message);
            if let Some(code) = error.code {
                js_error = js_error.with_code(code);
            }
            if let Some(stack) = error.stack {
                js_error = js_error.with_stack(stack);
            }
            js_error
        }
    }
}
#[cfg(feature = "esm-hooks")]
pub(crate) use hooks::HookError;

/// Wraps a [`JsError`] in a [`JsErrorBox`], defaulting an empty class name to `"Error"`.
pub(crate) fn js_error_to_box(mut error: JsError) -> JsErrorBox {
    if error.name.is_empty() {
        "Error".clone_into(&mut error.name);
    }
    JsErrorBox::from(error)
}
