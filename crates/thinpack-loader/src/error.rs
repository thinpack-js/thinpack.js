//! The loader's structured errors: a JavaScript `Error` with a `code` property
//! and, where one exists, the URL or path the failure names.

use std::borrow::Cow;
use std::fmt;

use thinpack_engine::ModuleError;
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

impl From<LoaderError> for ModuleError {
    fn from(error: LoaderError) -> Self {
        let mut module_error = Self::new("Error", error.message).with_code(error.code);
        if let Some(url) = error.url {
            module_error = module_error.with_property("url", url);
        }
        module_error
    }
}

#[cfg(feature = "esm-hooks")]
mod hooks {
    use std::borrow::Cow;
    use std::fmt;

    use thinpack_engine::{ExceptionInfo, ModuleError};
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

        /// Builds a hook failure from a structured engine exception.
        pub(crate) fn from_exception(exception: &ExceptionInfo) -> Self {
            let code = exception
                .code
                .clone()
                .or_else(|| exception.property("code").map(str::to_owned));
            let stack = exception
                .stack
                .clone()
                .or_else(|| exception.property("stack").map(str::to_owned));
            let class = if exception.name.is_empty() {
                "Error".to_owned()
            } else {
                exception.name.clone()
            };
            Self {
                class,
                message: exception.message.clone(),
                code,
                stack,
            }
        }

        /// Builds a hook failure from a host module-bridge error.
        pub(crate) fn from_module_error(error: ModuleError) -> Self {
            let property_code = error.property("code").map(str::to_owned);
            let property_stack = error.property("stack").map(str::to_owned);
            let ModuleError {
                name,
                message,
                code,
                stack,
                ..
            } = error;
            let class = if name.is_empty() {
                "Error".to_owned()
            } else {
                name
            };
            Self {
                class,
                message,
                code: code.or(property_code),
                stack: stack.or(property_stack),
            }
        }

        /// Encodes the failure for the JS side of the bridge, which rebuilds the error
        /// with the class, message, `code` and stack the hook threw.
        #[cfg(feature = "esm-hooks")]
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

    impl From<HookError> for ModuleError {
        fn from(error: HookError) -> Self {
            let name = if error.class.is_empty() {
                "Error".to_owned()
            } else {
                error.class
            };
            let mut module_error = Self::new(name, error.message);
            if let Some(code) = error.code {
                module_error = module_error.with_code(code);
            }
            if let Some(stack) = error.stack {
                module_error = module_error.with_stack(stack);
            }
            module_error
        }
    }
}
#[cfg(feature = "esm-hooks")]
pub(crate) use hooks::HookError;

/// Converts an engine module failure into the portable op error shape without
/// losing its class, message, code, stack or additional properties.
pub(crate) fn module_error_to_js_error(error: ModuleError) -> JsErrorBox {
    let mut properties = Vec::new();
    if let Some(code) = &error.code {
        properties.push(("code".to_owned(), code.clone()));
    }
    if let Some(stack) = &error.stack {
        properties.push(("stack".to_owned(), stack.clone()));
    }
    properties.extend(
        error
            .properties
            .into_iter()
            .filter(|(key, _)| key != "code" && key != "stack"),
    );
    let name = if error.name.is_empty() {
        "Error".to_owned()
    } else {
        error.name
    };
    JsErrorBox::new(name, error.message).with_properties(properties)
}
