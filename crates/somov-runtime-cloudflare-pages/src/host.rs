//! JavaScript host bridge used by the Pages WASM runtime.

use js_sys::{Function, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

/// Opaque failure from the JavaScript host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostError;

/// Per-request host object supplied by the Pages bridge.
#[derive(Clone)]
pub struct PagesHost {
    value: JsValue,
}

impl PagesHost {
    /// Wraps the JS host object.
    #[must_use]
    pub const fn new(value: JsValue) -> Self {
        Self { value }
    }

    fn method(&self, name: &str) -> Result<Function, HostError> {
        let function =
            Reflect::get(&self.value, &JsValue::from_str(name)).map_err(|_| HostError)?;
        function.dyn_into::<Function>().map_err(|_| HostError)
    }

    fn invoke(&self, name: &str, arguments: &[JsValue]) -> Result<JsValue, HostError> {
        let function = self.method(name)?;
        let array = js_sys::Array::new();
        for argument in arguments {
            array.push(argument);
        }
        function.apply(&self.value, &array).map_err(|_| HostError)
    }

    async fn invoke_async(&self, name: &str, arguments: &[JsValue]) -> Result<JsValue, HostError> {
        let value = self.invoke(name, arguments)?;
        let promise = value.dyn_into::<Promise>().map_err(|_| HostError)?;
        JsFuture::from(promise).await.map_err(|_| HostError)
    }

    /// Returns `Date.now()` from the JS runtime.
    pub fn now_millis(&self) -> Result<f64, HostError> {
        let value = self.invoke("nowMs", &[])?;
        value.as_f64().ok_or(HostError)
    }

    /// Executes a Fetch request through the JS host.
    pub async fn fetch(&self, request: JsValue) -> Result<JsValue, HostError> {
        self.invoke_async("fetch", &[request]).await
    }

    /// Executes an internal Durable Object request through the JS host.
    pub async fn do_fetch(
        &self,
        scope_hash: &str,
        path: &str,
        body: &str,
    ) -> Result<JsValue, HostError> {
        self.invoke_async(
            "doFetch",
            &[
                JsValue::from_str(scope_hash),
                JsValue::from_str(path),
                JsValue::from_str(body),
            ],
        )
        .await
    }
}

impl std::fmt::Debug for PagesHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PagesHost").finish_non_exhaustive()
    }
}
