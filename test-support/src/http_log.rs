use std::sync::{Arc, Mutex};

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCall {
    pub method: String,
    pub path: String,
    pub body: Option<Value>,
}

#[derive(Debug, Default)]
pub struct HttpCallLog {
    calls: Mutex<Vec<HttpCall>>,
}

impl HttpCallLog {
    pub fn record(&self, method: impl Into<String>, path: impl Into<String>, body: Option<Value>) {
        self.calls.lock().expect("lock").push(HttpCall {
            method: method.into(),
            path: path.into(),
            body,
        });
    }

    pub fn calls(&self) -> Vec<HttpCall> {
        self.calls.lock().expect("lock").clone()
    }

    pub fn clear(&self) {
        self.calls.lock().expect("lock").clear();
    }
}

pub type SharedHttpCallLog = Arc<HttpCallLog>;
