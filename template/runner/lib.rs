// Generated for the app by nsh-platform-harmonyos-gpui.
use std::cell::RefCell;
use openharmony_ability::OpenHarmonyApp;

thread_local! {
    static APPLICATION: RefCell<Option<backend::gpui::ApplicationHandle>> = const { RefCell::new(None) };
}

#[openharmony_ability_derive::ability]
fn openharmony_app(app: OpenHarmonyApp) {
    backend::init_logging();
    backend::set_ui_sets({{REGISTRIES}});
    let result = backend::launch(app, {{ROOT}});
    match result {
        Ok(handle) => APPLICATION.with(|slot| { slot.replace(Some(handle)); }),
        Err(error) => log::error!("NSH launch failed: {error:#}"),
    }
}
