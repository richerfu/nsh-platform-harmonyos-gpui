//! Settings and input commands for NativeWebViews.
use nsh_core::{WebProps, WebSource};

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebSettings {
    pub shared_cookies: bool,
    pub clear_cookies: bool,
    pub target_id: u32,
    pub window_id: Option<u32>,
    pub url: Option<String>,
    pub html: Option<String>,
    pub html_base_url: Option<String>,
    pub load_generation: u32,
    pub java_script_enabled: bool,
    pub scroll_enabled: bool,
    pub zoomable: bool,
    pub user_agent: Option<String>,
    pub injected_javascript: Option<String>,
    pub document_start_script: String,
    pub url_schemes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebHeader {
    pub header_key: String,
    pub header_value: String,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebCommand {
    pub target_id: u32,
    pub kind: String,
    pub url: Option<String>,
    pub headers: Option<Vec<WebHeader>>,
    pub script: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub request_id: Option<String>,
    pub download_id: Option<String>,
    pub path: Option<String>,
}

impl WebSettings {
    pub(crate) fn from_props(
        props: &WebProps,
        target_id: u32,
        window_id: Option<u32>,
        generation: u32,
        clear: bool,
        asset_url: impl Fn(&str) -> String,
    ) -> Self {
        const BRIDGE: &str = "window.nsh = window.nsh || { postMessage: function (data) { window.__nshNative.postMessage(String(data)); } };";
        let shared_cookies = !props.incognito;
        let (url, html, html_base_url) = match &props.source {
            WebSource::None => (Some("about:blank".into()), None, None),
            WebSource::Uri(uri) => (Some(asset_url(uri)), None, None),
            WebSource::Html { html, base_url } => (
                None,
                Some(html.to_string()),
                base_url.as_deref().map(&asset_url),
            ),
        };
        let document_start_script = props
            .injected_js_before
            .as_ref()
            .map_or_else(|| BRIDGE.to_owned(), |script| format!("{BRIDGE}\n{script}"));
        WebSettings {
            target_id,
            window_id,
            shared_cookies,
            clear_cookies: !shared_cookies && clear,
            url,
            html,
            html_base_url,
            load_generation: generation.max(1),
            java_script_enabled: props.javascript_enabled,
            scroll_enabled: props.scrollable,
            zoomable: props.zoomable,
            user_agent: props.user_agent.as_deref().map(str::to_owned),
            injected_javascript: props.injected_js.as_deref().map(str::to_owned),
            document_start_script,
            url_schemes: props
                .url_schemes
                .iter()
                .map(|s| s.scheme().to_owned())
                .collect(),
        }
    }
}
impl WebCommand {
    pub(crate) fn post_message_script(data: &str) -> String {
        let literal = serde_json::to_string(data).expect("string literal");
        format!(
            "window.dispatchEvent(new MessageEvent('message',{{data:{literal}}}));document.dispatchEvent(new MessageEvent('message',{{data:{literal}}}));"
        )
    }

    pub(crate) fn input(target_id: u32, input: nsh_core::WebInput) -> Option<Self> {
        use nsh_core::{WebInput, WebKey};
        let mut command = WebCommand {
            target_id,
            ..Default::default()
        };
        match input {
            WebInput::Click { x, y } => {
                command.kind = "input-click".into();
                command.x = Some(f64::from(x.0));
                command.y = Some(f64::from(y.0));
            }
            WebInput::Text(text) => {
                command.kind = "input-text".into();
                command.script = Some(text);
            }
            WebInput::Key(key) => {
                command.kind = "input-key".into();
                command.script = Some(
                    match key {
                        WebKey::Enter => "Enter",
                        WebKey::Tab => "Tab",
                        WebKey::Escape => "Escape",
                        WebKey::Backspace => "Backspace",
                        _ => return None,
                    }
                    .into(),
                );
            }
            _ => return None,
        }

        Some(command)
    }
}
