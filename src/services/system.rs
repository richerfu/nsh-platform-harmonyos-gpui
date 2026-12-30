//! Wire types shared with the ArkTS feature drivers.
pub(crate) use super::picker_core::PickedHandle;
use napi_derive_ohos::napi;

#[napi(object)]
pub(crate) struct PickedDescriptor {
    pub fd: i32,
    pub name: String,
}
impl PickedDescriptor {
    pub(crate) fn retain(self) -> std::io::Result<PickedHandle> {
        super::picker_core::retain_picked_fd(self.fd, self.name, None, None, None)
    }
}

#[derive(Default, serde::Serialize)]
pub(crate) struct SystemCommand {
    pub(crate) op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) paths: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
}

#[napi(object)]
pub(crate) struct SystemEvent {
    pub phase: Option<String>,
    pub text: Option<String>,
    pub error: Option<String>,
    pub code: Option<String>,
}
