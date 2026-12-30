//! Pure platform logic exercised on hosts without the NDK.
#[path = "../src/viewport.rs"]
mod viewport;

#[test]
fn fullscreen_insets_are_already_in_logical_pixels() {
    let size = [400., 800.];
    assert_eq!(
        viewport::overlap([0., 0., 400., 800.], size, [32., 0., 12., 0.], 530.),
        [32., 0., 12., 0., 270.]
    );
}

#[test]
fn embedded_surface_reports_only_the_intersection() {
    let size = [400., 800.];
    let edges = [32., 10., 12., 8.];
    assert_eq!(
        viewport::overlap([10., 40., 320., 360.], size, edges, 500.),
        [0.; 5]
    );
    assert_eq!(
        viewport::overlap([4., 20., 390., 780.], size, edges, 600.),
        [12., 4., 12., 4., 200.]
    );
    assert_eq!(
        viewport::overlap([0., 705., 100., 60.], size, edges, 500.)[4],
        60.
    );
}

#[test]
fn configuration_uses_only_finite_positive_font_scales() {
    for value in [-1., 0., f64::NAN, f64::INFINITY, f64::MAX] {
        assert_eq!(viewport::font_scale(value), 1.);
    }
    assert_eq!(viewport::font_scale(1.25), 1.25);
}

#[test]
fn phone_soft_keyboard_viewport_and_duration() {
    // Fullscreen Phone: keyboard hidden (844dp tall, 38dp status bar, 28dp home bar).
    assert_eq!(
        viewport::overlap_with_ime(
            [0., 0., 400., 844.],
            [400., 844.],
            [38., 0., 28., 0.],
            844.,
            0.
        ),
        [38., 0., 28., 0., 0.]
    );
    // Fullscreen Phone: 300dp soft keyboard visible -> safe_area.bottom stays 28dp, keyboard_height is 300dp.
    assert_eq!(
        viewport::overlap_with_ime(
            [0., 0., 400., 844.],
            [400., 844.],
            [38., 0., 28., 0.],
            544.,
            0.
        ),
        [38., 0., 28., 0., 300.]
    );
    // Uninitialized visual_bottom (0) must not claim the whole screen as keyboard.
    assert_eq!(
        viewport::overlap_with_ime(
            [0., 0., 400., 844.],
            [400., 844.],
            [38., 0., 28., 0.],
            0.,
            0.
        ),
        [38., 0., 28., 0., 0.]
    );
    // Platform reports keyboard via WindowInsets::ime.bottom while visual_bottom is full height.
    assert_eq!(
        viewport::overlap_with_ime(
            [0., 0., 400., 844.],
            [400., 844.],
            [38., 0., 28., 0.],
            844.,
            300.
        ),
        [38., 0., 28., 0., 300.]
    );
    // Embedded host container already shrunk to 544dp above keyboard: no double subtraction.
    assert_eq!(
        viewport::overlap_with_ime(
            [0., 0., 400., 544.],
            [400., 844.],
            [38., 0., 28., 0.],
            544.,
            0.
        ),
        [38., 0., 0., 0., 0.]
    );
    // 2in1 Desktop: keyboard_duration is 0; Phone animated is 250ms unless reduce_motion.
    assert_eq!(viewport::keyboard_duration(true, false), 0.0);
    assert_eq!(viewport::keyboard_duration(false, true), 0.0);
    assert_eq!(viewport::keyboard_duration(false, false), 250.0);
}

#[path = "../src/altgr.rs"]
mod altgr;

#[test]
fn alt_graph_distinguishes_typing_from_shortcuts() {
    // Ctrl+Alt+Q typing '@' on German layout -> AltGr.
    assert!(altgr::is_alt_graph(
        "q",
        Some("@"),
        true,
        true,
        false,
        false
    ));
    // RightAlt+2 typing '²' without Ctrl -> AltGr.
    assert!(altgr::is_alt_graph(
        "2",
        Some("²"),
        false,
        true,
        false,
        false
    ));
    // Ctrl+Alt+K shortcut with no printable char -> NOT AltGr.
    assert!(!altgr::is_alt_graph("k", None, true, true, false, false));
    // Ctrl+Alt+K echoing base letter 'k' -> NOT AltGr.
    assert!(!altgr::is_alt_graph(
        "k",
        Some("k"),
        true,
        true,
        false,
        false
    ));
    assert!(!altgr::is_alt_graph(
        "k",
        Some("K"),
        true,
        true,
        false,
        false
    ));
    // Meta/Function modifiers -> NOT AltGr.
    assert!(!altgr::is_alt_graph(
        "q",
        Some("@"),
        true,
        true,
        true,
        false
    ));
    assert!(!altgr::is_alt_graph(
        "q",
        Some("@"),
        true,
        true,
        false,
        true
    ));
    // Control chars -> NOT AltGr.
    assert!(!altgr::is_alt_graph(
        "m",
        Some("\r"),
        true,
        true,
        false,
        false
    ));
}

#[path = "../src/clip_poly.rs"]
mod clip_poly;

#[test]
fn polygon_clip_handles_convex_concave_and_evenodd_star() {
    use nsh_core::canvas::FillRule;

    // 1. Convex triangle.
    let tri = [(50.0, 0.0), (100.0, 100.0), (0.0, 100.0)];
    assert!(clip_poly::is_convex(&tri));
    let pieces = clip_poly::decompose_to_convex(&tri, FillRule::NonZero);
    assert_eq!(pieces.len(), 1);
    assert!(clip_poly::point_in_polygon(
        &tri,
        FillRule::NonZero,
        (50.0, 60.0)
    ));
    assert!(!clip_poly::point_in_polygon(
        &tri,
        FillRule::NonZero,
        (5.0, 5.0)
    ));

    // 2. Concave chevron (notch at top center).
    let chevron = [
        (0.0, 0.0),
        (50.0, 40.0),
        (100.0, 0.0),
        (100.0, 100.0),
        (0.0, 100.0),
    ];
    assert!(!clip_poly::is_convex(&chevron));
    let pieces = clip_poly::decompose_to_convex(&chevron, FillRule::NonZero);
    assert!(pieces.len() >= 2);
    for p in &pieces {
        assert!(clip_poly::is_convex(p));
    }
    // Notch point (50, 20) is OUTSIDE; body point (50, 70) is INSIDE.
    assert!(!clip_poly::point_in_polygon(
        &chevron,
        FillRule::NonZero,
        (50.0, 20.0)
    ));
    assert!(clip_poly::point_in_polygon(
        &chevron,
        FillRule::NonZero,
        (50.0, 70.0)
    ));
    assert!(!pieces.iter().any(|p| clip_poly::point_in_polygon(
        p,
        FillRule::NonZero,
        (50.0, 20.0)
    )));
    assert!(
        pieces
            .iter()
            .any(|p| clip_poly::point_in_polygon(p, FillRule::NonZero, (50.0, 70.0)))
    );

    // 3. Self-intersecting 5-point star: MUST NOT be classified as convex,
    //    and EvenOdd cuts a hole in the center pentagon while NonZero fills it.
    let star: Vec<(f32, f32)> = (0..5)
        .map(|i| {
            let idx = (i * 2) % 5;
            let angle = -std::f32::consts::FRAC_PI_2 + idx as f32 * std::f32::consts::TAU / 5.0;
            (50.0 + 45.0 * angle.cos(), 50.0 + 45.0 * angle.sin())
        })
        .collect();
    assert!(!clip_poly::is_convex(&star));
    assert!(!clip_poly::point_in_polygon(
        &star,
        FillRule::EvenOdd,
        (50.0, 50.0)
    ));
    assert!(clip_poly::point_in_polygon(
        &star,
        FillRule::NonZero,
        (50.0, 50.0)
    ));

    for rule in [FillRule::EvenOdd, FillRule::NonZero] {
        let pieces = clip_poly::decompose_to_convex(&star, rule);
        assert!(!pieces.is_empty());
        for p in &pieces {
            assert!(clip_poly::is_convex(p));
        }
        // Verify decomposition agrees with point_in_polygon across an interior grid
        // (skipping exact boundary pixels within 0.5pt).
        for gy in 1..40 {
            for gx in 1..40 {
                let pt = (gx as f32 * 2.5 + 0.37, gy as f32 * 2.5 + 0.41);
                let expected = clip_poly::point_in_polygon(&star, rule, pt);
                let covered = pieces
                    .iter()
                    .any(|p| clip_poly::point_in_polygon(p, FillRule::NonZero, pt));
                assert_eq!(
                    covered, expected,
                    "mismatch at {pt:?} for {rule:?} (covered={covered}, expected={expected})"
                );
            }
        }
    }
}

#[path = "../src/hap/mod.rs"]
mod hap;

#[path = "../src/services/speech/registry.rs"]
mod speech_registry;

#[path = "../src/web_evaluation.rs"]
mod web_evaluation;

#[allow(dead_code)]
#[path = "../src/services/executor.rs"]
mod executor;

#[path = "../src/services/net/transport.rs"]
mod transport;

#[path = "../src/dialog_policy.rs"]
mod dialog_policy;

#[path = "../src/services/picker_core.rs"]
mod picker_core;

#[path = "../src/services/network_monitor_core.rs"]
mod network_monitor_core;

#[path = "../src/web_downloads.rs"]
mod web_downloads;

#[path = "../src/web_policy.rs"]
mod web_policy;

#[path = "../src/quit_request.rs"]
mod quit_request;

#[test]
fn dialog_buttons_never_default_or_autofocus_destructive() {
    use nsh_core::{DialogButton, DialogButtonStyle};

    let only_destructive = [DialogButton {
        text: "Delete".into(),
        style: DialogButtonStyle::Destructive,
    }];
    assert_eq!(dialog_policy::default_button_index(&only_destructive), None);
    assert_eq!(
        dialog_policy::initial_focus_button_index(&only_destructive),
        None
    );

    let destructive_and_cancel = [
        DialogButton {
            text: "Delete".into(),
            style: DialogButtonStyle::Destructive,
        },
        DialogButton {
            text: "Cancel".into(),
            style: DialogButtonStyle::Cancel,
        },
    ];
    assert_eq!(
        dialog_policy::default_button_index(&destructive_and_cancel),
        None
    );
    assert_eq!(
        dialog_policy::initial_focus_button_index(&destructive_and_cancel),
        Some(1)
    );

    let cancel_and_two_defaults = [
        DialogButton {
            text: "Cancel".into(),
            style: DialogButtonStyle::Cancel,
        },
        DialogButton {
            text: "Later".into(),
            style: DialogButtonStyle::Default,
        },
        DialogButton {
            text: "Save".into(),
            style: DialogButtonStyle::Default,
        },
    ];
    assert_eq!(
        dialog_policy::default_button_index(&cancel_and_two_defaults),
        Some(2)
    );
    assert_eq!(
        dialog_policy::initial_focus_button_index(&cancel_and_two_defaults),
        Some(2)
    );
}

#[test]
fn dialog_input_required_gating_and_utf16_ime_editing() {
    use nsh_core::{DialogButtonStyle, DialogInput};

    let mut req = DialogInput::new("hello");
    req.placeholder = Some("Enter name".into());
    req.select_all = true;
    req.required = true;
    let mut state = dialog_policy::DialogInputState::from_request(&req);
    assert_eq!(state.selected_text(), "hello");
    assert!(state.button_enabled(DialogButtonStyle::Default));
    assert!(state.button_enabled(DialogButtonStyle::Cancel));

    // Replacing selection with empty disables non-Cancel buttons when required.
    state.backspace();
    assert_eq!(state.value, "");
    assert!(!state.button_enabled(DialogButtonStyle::Default));
    assert!(!state.button_enabled(DialogButtonStyle::Destructive));
    assert!(state.button_enabled(DialogButtonStyle::Cancel));

    // IME preedit + commit with multi-byte CJK & surrogate-pair emoji.
    state.replace_and_mark_utf16(None, "ni", None);
    assert_eq!(state.marked_utf16(), Some(0..2));
    assert_eq!(state.value, "ni");
    state.replace_utf16(None, "你好😀");
    assert_eq!(state.marked_utf16(), None);
    assert_eq!(state.value, "你好😀");
    assert_eq!(state.utf16_len(), 4); // 1 + 1 + 2 UTF-16 code units
    assert!(state.button_enabled(DialogButtonStyle::Default));

    // Selection + left/home/end navigation, forward delete, UTF-16 range queries, & newline sanitization.
    state.insert("\nworld");
    assert_eq!(state.value, "你好😀 world");
    state.move_home(false);
    state.move_right(true);
    assert_eq!(state.selected_text(), "你");
    assert_eq!(state.selection_utf16(), 0..1);
    assert_eq!(
        state.text_for_utf16_range(0..4),
        ("你好😀".to_owned(), 0..4)
    );
    state.set_selection_utf16(1..2);
    assert_eq!(state.selected_text(), "好");
    state.move_end(false);
    state.move_left(false);
    assert!(state.delete_forward());
    assert_eq!(state.value, "你好😀 worl");
    state.select_all();
    assert_eq!(state.selected_text(), "你好😀 worl");
}

#[test]
fn dialog_tokens_override_and_wcag_contrast_guard() {
    // Default theme produces no overrides.
    let default_tokens = nsh_base::tokens_of(None).expect("default tokens");
    assert_eq!(
        dialog_policy::resolve_dialog_theme(Some(&default_tokens), false),
        None
    );

    // Custom high-contrast primary & popover tokens are accepted.
    let custom = nsh_base::theme_overrides(
        r##"{
            "cssVars": {
                "light": {
                    "popover": "#ffffff",
                    "popover-foreground": "#111111",
                    "primary": "#0b57d0",
                    "primary-foreground": "#ffffff",
                    "destructive": "#b3261e"
                },
                "dark": {
                    "popover": "#141414",
                    "popover-foreground": "#f5f5f5",
                    "primary": "#1a1a1a",
                    "primary-foreground": "#ffffff"
                }
            }
        }"##,
    )
    .expect("valid custom tokens");
    let light = dialog_policy::resolve_dialog_theme(Some(&custom), false)
        .expect("light theme should resolve");
    assert!(light.surface.is_some());
    assert!(light.button.is_some());
    assert!(light.button_foreground.is_some());
    assert!(light.destructive.is_some());

    // Dark theme primary (#1a1a1a) fails WCAG 3:1 contrast on dark surface (#141414) -> rejected.
    let dark = dialog_policy::resolve_dialog_theme(Some(&custom), true)
        .expect("dark theme should resolve");
    assert!(dark.surface.is_some());
    assert_eq!(dark.button, None);
    assert_eq!(dark.button_foreground, None);
}

#[test]
fn picker_filters_cap_path_validation_and_size_guard() {
    use nsh_core::file_dialog::FileFilter;
    use nsh_core::picker::{FilePickRequest, PickedStatus};

    // 100-item cap and deduplication.
    let mut filters = Vec::new();
    for i in 0..120 {
        filters.push(FileFilter::new(
            format!("Type|{i}"),
            vec![format!("ext{i}"), format!(".ext{i}"), "bad ext".into()],
        ));
    }
    let open_filters = picker_core::format_ohos_open_filters(&filters);
    assert_eq!(open_filters.len(), 100);
    assert_eq!(open_filters[0], "Type 0|.ext0");

    let save_choices = picker_core::format_ohos_save_choices(&filters);
    assert_eq!(save_choices.len(), 100);
    assert_eq!(save_choices[0], "Type 0|.ext0");

    // Path validation & JSON parsing.
    assert!(picker_core::validate_existing_file_request_path(std::path::Path::new("")).is_err());
    assert!(
        picker_core::validate_existing_file_request_path(std::path::Path::new("relative.txt"))
            .is_err()
    );
    assert!(
        picker_core::validate_existing_file_request_path(std::path::Path::new(
            "file://docs/storage/Users/currentUser/a.txt"
        ))
        .is_ok()
    );
    assert_eq!(
        picker_core::parse_file_request_paths(Some(r#"["/a/b.txt","","/c/d.txt"]"#)),
        vec![
            std::path::PathBuf::from("/a/b.txt"),
            std::path::PathBuf::from("/c/d.txt"),
        ]
    );

    // Oversized file emits TooLarge without reading into RAM.
    let dir = tempfile::tempdir().expect("tempdir");
    let small_path = dir.path().join("small.txt");
    let big_path = dir.path().join("big.bin");
    std::fs::write(&small_path, b"hello").unwrap();
    std::fs::write(&big_path, vec![0xABu8; 2048]).unwrap();
    assert!(picker_core::validate_existing_file_request_path(&small_path).is_ok());

    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let f_small = std::fs::File::open(&small_path).unwrap();
        let f_big = std::fs::File::open(&big_path).unwrap();
        let h_small = picker_core::retain_picked_fd(
            f_small.as_raw_fd(),
            "small.txt".into(),
            None,
            None,
            None,
        )
        .unwrap();
        let h_big =
            picker_core::retain_picked_fd(f_big.as_raw_fd(), "big.bin".into(), None, None, None)
                .unwrap();
        let mut req = FilePickRequest::default();
        req.limit = 10;
        req.max_size = Some(1024);
        let picked = picker_core::read_picked_files(vec![h_small, h_big], &req);
        assert_eq!(picked.len(), 2);
        assert_eq!(picked[0].status, PickedStatus::Read);
        assert_eq!(picked[0].data.as_ref(), b"hello");
        assert_eq!(picked[1].status, PickedStatus::TooLarge);
        assert!(picked[1].data.is_empty());
        assert_eq!(picked[1].len, 2048);

        // Picked images carry MIME + natural pixel dimensions from ArkTS.
        let img_path = dir.path().join("photo.jpg");
        std::fs::write(&img_path, b"\xFF\xD8\xFF\xE0fakejpeg").unwrap();
        let f_img = std::fs::File::open(&img_path).unwrap();
        let h_img = picker_core::retain_picked_fd(
            f_img.as_raw_fd(),
            "photo.jpg".into(),
            Some("image/jpeg".into()),
            Some(320),
            Some(240),
        )
        .unwrap();
        let img_req = nsh_core::picker::PickRequest::default();
        let images = picker_core::read_picked_images(vec![h_img], &img_req);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].mime.as_str(), "image/jpeg");
        assert_eq!(images[0].size.width.0, 320);
        assert_eq!(images[0].size.height.0, 240);
    }
}

#[test]
fn network_monitor_classification_and_dedup() {
    use network_monitor_core::{Bearer, MonitorCore, classify_network};
    use nsh_core::platform::NetworkKind;

    let offline = classify_network(false, None, None);
    assert_eq!(offline.kind, NetworkKind::None);
    assert!(!offline.expensive);

    let wifi = classify_network(true, Some((&[Bearer::Wifi], true)), Some(false));
    assert_eq!(wifi.kind, NetworkKind::Wifi);
    assert!(!wifi.expensive);

    let cell = classify_network(true, Some((&[Bearer::Cellular], false)), Some(true));
    assert_eq!(cell.kind, NetworkKind::Cellular);
    assert!(cell.expensive);

    let wired = classify_network(true, Some((&[Bearer::Ethernet], true)), Some(false));
    assert_eq!(wired.kind, NetworkKind::Wired);
    assert!(!wired.expensive);

    let other = classify_network(true, Some((&[Bearer::Other], true)), Some(false));
    assert_eq!(other.kind, NetworkKind::Other);

    let core = MonitorCore::<u32, u32>::default();
    let mut reg_calls = 0usize;
    core.ensure_registered(|| {
        reg_calls += 1;
        Ok(42u32)
    });
    core.ensure_registered(|| {
        reg_calls += 1;
        Ok(99u32)
    });
    assert_eq!(reg_calls, 1);
    let token = std::sync::Arc::new(1u32);
    let delivered = std::cell::RefCell::new(Vec::new());
    core.subscribe(
        std::sync::Arc::downgrade(&token),
        offline,
        |_| true,
        || wifi,
        |_, net| delivered.borrow_mut().push(net),
    );
    assert_eq!(*delivered.borrow(), vec![wifi]);
    // Identical state does not re-emit.
    core.notify(|_| true, || wifi, |_, net| delivered.borrow_mut().push(net));
    assert_eq!(delivered.borrow().len(), 1);
    // Transition emits once.
    core.notify(|_| true, || cell, |_, net| delivered.borrow_mut().push(net));
    assert_eq!(*delivered.borrow(), vec![wifi, cell]);
}

#[test]
fn webview_policy_downloads_ranges_and_phase_routing() {
    use nsh_core::access::Access;
    use web_policy::ReceiveAction;

    // Receive phase routing never turns "ready", "press", or unknown phases into NavigationStateChange.
    assert_eq!(
        web_policy::classify_nav_phase("ready"),
        ReceiveAction::Ready
    );
    assert_eq!(
        web_policy::classify_nav_phase("press"),
        ReceiveAction::Press
    );
    assert_eq!(
        web_policy::classify_nav_phase("start"),
        ReceiveAction::LoadStart
    );
    assert_eq!(
        web_policy::classify_nav_phase("finish"),
        ReceiveAction::LoadFinish
    );
    assert_eq!(
        web_policy::classify_nav_phase("navigation"),
        ReceiveAction::NavigationState
    );
    assert_eq!(
        web_policy::classify_nav_phase("title"),
        ReceiveAction::NavigationState
    );
    assert_eq!(
        web_policy::classify_nav_phase("unknown-phase"),
        ReceiveAction::Ignore
    );

    // Asset URL rewriting & MIME lookup.
    assert_eq!(
        web_policy::asset_url("asset:/web/index.html"),
        "nsh-asset://localhost/web/index.html"
    );
    assert_eq!(
        web_policy::asset_name_from_url("nsh-asset://localhost/web/hello%20world.js?v=1#top"),
        Some("web/hello world.js".to_owned())
    );
    assert_eq!(web_policy::asset_mime_type("app.mjs"), "text/javascript");
    assert_eq!(web_policy::asset_mime_type("pic.svg"), "image/svg+xml");

    // HTTP byte range parsing.
    assert_eq!(
        web_policy::parse_byte_range("bytes=0-9", 100),
        Some(Ok((0, 9)))
    );
    assert_eq!(
        web_policy::parse_byte_range("bytes=90-", 100),
        Some(Ok((90, 99)))
    );
    assert_eq!(
        web_policy::parse_byte_range("bytes=-10", 100),
        Some(Ok((90, 99)))
    );
    assert_eq!(
        web_policy::parse_byte_range("bytes=100-110", 100),
        Some(Err(()))
    );
    assert_eq!(web_policy::parse_byte_range("bytes=0-1, 4-5", 100), None);

    // Navigation policy allows `nsh-asset://` and registered `url_schemes` when webviews are granted.
    let mut declared = nsh_core::access::Capabilities::all();
    declared.webview = Some(vec![
        nsh_core::access::HostPattern::new("example.test").unwrap(),
    ]);
    let granted = Access {
        declared,
        granted: None,
    };
    let schemes = vec!["app-image".to_owned()];
    assert!(web_policy::allows_navigation(
        &granted,
        "nsh-asset://localhost/index.html",
        &schemes,
        None,
        None
    ));
    assert!(web_policy::allows_navigation(
        &granted,
        "app-image://thumb/42",
        &schemes,
        None,
        None
    ));
    assert!(!web_policy::allows_navigation(
        &granted,
        "https://evil.test/",
        &schemes,
        None,
        None
    ));

    // Download staging validation & filename sanitization.
    assert_eq!(
        web_downloads::sanitize_filename("../../report.pdf"),
        "report.pdf"
    );
    assert_eq!(web_downloads::sanitize_filename(".."), "download");
    assert_eq!(web_downloads::parse_request_id(Some("42")), Some(42));
    let dir = tempfile::tempdir().expect("tempdir");
    let fresh = dir.path().join("staged.bin");
    assert!(web_downloads::validate_staging_path(&fresh).is_ok());
    std::fs::write(&fresh, b"exists").unwrap();
    assert!(web_downloads::validate_staging_path(&fresh).is_err());
    assert!(web_downloads::validate_staging_path(std::path::Path::new("rel.bin")).is_err());

    // Download offer, progress, end, and reply payloads.
    let offer = web_downloads::build_offer_payload(
        "dl-1".into(),
        "https://example.test/a.pdf".into(),
        "../a.pdf",
        Some("application/pdf".into()),
        1024.0,
        Some("GET".into()),
    );
    assert!(!matches!(offer, nsh_core::EventPayload::None));
    let progress = web_downloads::build_progress_payload("dl-1".into(), 512.0);
    assert!(!matches!(progress, nsh_core::EventPayload::None));
    assert!(
        web_downloads::build_end_payload("dl-1".into(), "finished", 1024.0, None, None, None)
            .is_some()
    );
    assert!(
        web_downloads::build_end_payload(
            "dl-1".into(),
            "failed",
            0.0,
            Some("network".into()),
            Some(-2),
            None,
        )
        .is_some()
    );
    assert!(
        web_downloads::build_end_payload("dl-1".into(), "unknown", 0.0, None, None, None).is_none()
    );
    assert!(web_downloads::build_reply_payload(Some("7"), true, None).is_some());
    assert!(web_downloads::build_reply_payload(Some("7"), false, Some("denied".into())).is_some());
    assert!(web_downloads::build_reply_payload(None, true, None).is_none());
}

#[test]
fn quit_request_parking_and_system_confirmation() {
    use nsh_core::desktop::{QuitMode, QuitRequestOptions};

    let q = quit_request::QuitRequests::default();
    assert!(!q.should_park_on_main_close());
    q.set_mode(QuitMode::Explicit);
    assert!(q.should_park_on_main_close());
    q.set_mode(QuitMode::LastWindowClosed);
    assert!(!q.should_park_on_main_close());
    q.set_tray_active(true);
    assert!(q.should_park_on_main_close());

    // User quit request without listener -> not intercepted.
    assert_eq!(q.ask(true, false), (false, false));

    // User quit request with listener -> intercepted, system quit still not intercepted until opted in.
    q.set_listening(true);
    assert!(!q.intercepts_system_quit(true));
    assert_eq!(q.ask(true, true), (false, false));
    assert_eq!(q.ask(true, false), (true, true));
    assert!(q.cancel());
    assert!(!q.cancel());

    // System quit option enabled -> both user and OS termination intercepted.
    let mut opts = QuitRequestOptions::default();
    opts.system = true;
    q.set_options(opts);
    assert!(q.intercepts_system_quit(true));
    assert_eq!(q.ask(true, true), (true, true));
    assert_eq!(q.pending(), Some(true));
    // Duplicate OS prompt while pending does not re-emit.
    assert_eq!(q.ask(true, true), (true, false));
    q.approve();
    assert_eq!(q.pending(), None);
    q.stopped();
    assert!(!q.should_park_on_main_close());
    assert!(!q.intercepts_system_quit(true));
}

#[path = "../src/ime_edit.rs"]
mod ime_edit;

#[test]
fn partial_utf16_emoji_preedit_splicing() {
    // Marked text "A😀B" starting at UTF-16 offset 3 (e.g. after "hi ").
    // UTF-16 units inside marked: A=0..1, 😀=1..3, B=3..4 (total 4).
    let after_b = ime_edit::splice_preedit("A😀B", 3, 6..7, "", None).expect("inside preedit");
    assert_eq!(after_b.text, "A😀");
    assert_eq!(after_b.cursor_byte, "A😀".len());
    assert_eq!(after_b.selected_utf16, 3..3);

    // Backspace deletes the 2-unit surrogate pair emoji cleanly.
    let after_emoji =
        ime_edit::splice_preedit(&after_b.text, 3, 4..6, "", None).expect("inside preedit");
    assert_eq!(after_emoji.text, "A");
    assert_eq!(after_emoji.cursor_byte, 1);
    assert_eq!(after_emoji.selected_utf16, 1..1);

    // Half-surrogate range (low surrogate unit 2..3 of "A😀B") still removes whole emoji safely.
    let half_surrogate =
        ime_edit::splice_preedit("A😀B", 3, 5..6, "", None).expect("inside preedit");
    assert_eq!(half_surrogate.text, "AB");
    assert_eq!(half_surrogate.cursor_byte, 1);
    assert_eq!(half_surrogate.selected_utf16, 1..1);

    // Deleting the final character empties the preedit cleanly.
    let empty =
        ime_edit::splice_preedit(&after_emoji.text, 3, 3..4, "", None).expect("inside preedit");
    assert!(empty.text.is_empty());
    assert_eq!(empty.cursor_byte, 0);
    assert_eq!(empty.selected_utf16, 0..0);

    // Partial replacement inside preedit preserves unaffected characters and target clause.
    let replaced =
        ime_edit::splice_preedit("ni", 0, 1..2, "hao", Some(0..3)).expect("inside preedit");
    assert_eq!(replaced.text, "nhao");
    assert_eq!(replaced.cursor_byte, 4);
    assert_eq!(replaced.target_bytes, Some((1, 4)));
    assert_eq!(replaced.selected_utf16, 1..4);

    // Range reaching outside marked range returns None.
    assert!(ime_edit::splice_preedit("A😀B", 3, 2..4, "", None).is_none());
    assert!(ime_edit::splice_preedit("A😀B", 3, 6..8, "", None).is_none());
}

#[path = "../src/window_wire.rs"]
mod window_wire;

#[test]
fn merged_window_apply_preserves_buttons_app_controls_and_clears_limits() {
    use nsh_core::{
        Points, Size,
        desktop::{
            TitleBarControls, TitleBarOptions, TitleBarStyle, WindowAttributes, WindowFrameStyle,
        },
    };

    // 1. Set closable: false, then send a partial patch setting only minimizable: false.
    let mut merged = WindowAttributes::default();
    let mut patch1 = WindowAttributes::default();
    patch1.closable = Some(false);
    merged.merge(&patch1);

    let mut patch2 = WindowAttributes::default();
    patch2.minimizable = Some(false);
    merged.merge(&patch2);

    let wire = window_wire::build_window_apply_payload(42, 2.0, &merged, &patch2)
        .expect("button patch produces payload");
    assert_eq!(wire["windowId"], 42);
    assert_eq!(wire["buttonsVisible"], true);
    assert_eq!(wire["closable"], false);
    assert_eq!(wire["minimizable"], false);
    assert_eq!(wire["maximizable"], true);

    // 2. TitleBarControls::App hides native buttons while keeping hidden decorVisible: false.
    let mut bar = TitleBarOptions::default();
    bar.style = TitleBarStyle::Hidden;
    bar.controls = TitleBarControls::App;
    bar.height = Some(Points(44.0));
    let mut patch3 = WindowAttributes::default();
    patch3.title_bar = Some(bar);
    merged.merge(&patch3);
    let wire3 = window_wire::build_window_apply_payload(0, 2.0, &merged, &patch3)
        .expect("titleBar patch produces payload");
    assert_eq!(wire3["decorVisible"], false);
    assert_eq!(wire3["buttonsVisible"], false);
    assert_eq!(wire3["decorHeight"], 44.0);
    assert_eq!(wire3["closable"], false);

    // 3. Frameless frame keeps buttonsVisible: false even if a later button patch arrives.
    let mut patch4 = WindowAttributes::default();
    patch4.frame = Some(WindowFrameStyle::None);
    merged.merge(&patch4);
    let wire4 = window_wire::build_window_apply_payload(0, 2.0, &merged, &patch4)
        .expect("frame patch produces payload");
    assert_eq!(wire4["decorVisible"], false);
    assert_eq!(wire4["buttonsVisible"], false);

    // 4. Setting and explicitly clearing min_size / max_size (`Some(None)`).
    let mut set_limits = WindowAttributes::default();
    set_limits.min_size = Some(Some(Size::new(Points(300.0), Points(200.0))));
    set_limits.max_size = Some(Some(Size::new(Points(900.0), Points(700.0))));
    merged.merge(&set_limits);
    let wire_set = window_wire::build_window_apply_payload(7, 2.0, &merged, &set_limits)
        .expect("limits payload");
    assert_eq!(wire_set["minWidth"], 600.0);
    assert_eq!(wire_set["minHeight"], 400.0);
    assert_eq!(wire_set["maxWidth"], 1800.0);
    assert_eq!(wire_set["maxHeight"], 1400.0);

    let mut clear_limits = WindowAttributes::default();
    clear_limits.min_size = Some(None);
    clear_limits.max_size = Some(None);
    merged.merge(&clear_limits);
    let wire_clear = window_wire::build_window_apply_payload(7, 2.0, &merged, &clear_limits)
        .expect("clear limits payload");
    assert_eq!(wire_clear["clearMinSize"], true);
    assert_eq!(wire_clear["clearMaxSize"], true);
    assert!(wire_clear.get("minWidth").is_none());
    assert!(wire_clear.get("maxWidth").is_none());
}

#[test]
fn customize_schemes_validation_and_cap() {
    assert!(web_policy::is_valid_custom_scheme("myapp"));
    assert!(web_policy::is_valid_custom_scheme("a1.b+c-d"));
    assert!(web_policy::is_valid_custom_scheme(&"a".repeat(32)));
    assert!(!web_policy::is_valid_custom_scheme(""));
    assert!(!web_policy::is_valid_custom_scheme("1app"));
    assert!(!web_policy::is_valid_custom_scheme("my_app"));
    assert!(!web_policy::is_valid_custom_scheme("bad://scheme"));
    assert!(!web_policy::is_valid_custom_scheme(&"a".repeat(33)));

    let raw = [
        "nsh-asset",
        "AppOne",
        "appone",
        "bad_scheme",
        "2invalid",
        "s1",
        "s2",
        "s3",
        "s4",
        "s5",
        "s6",
        "s7",
        "s8",
        "s9",
        "s10",
    ];
    let sanitized = web_policy::sanitize_custom_schemes(raw);
    // Max 9 user schemes alongside built-in `nsh-asset` (10 total for ArkWeb).
    assert_eq!(sanitized.len(), web_policy::MAX_CUSTOM_SCHEMES - 1);
    assert_eq!(sanitized[0], "appone");
    assert!(!sanitized.contains(&"nsh-asset".to_owned()));
    assert!(!sanitized.contains(&"bad_scheme".to_owned()));
    assert!(!sanitized.contains(&"s9".to_owned()));
}

#[test]
fn clip_mask_intersection_combines_ancestor_and_child_coverage() {
    let mut child = [0u8, 255, 255, 128, 200, 64];
    let parent = [255u8, 0, 255, 128, 128, 255];
    clip_poly::intersect_mask_bytes(&mut child, &parent);
    assert_eq!(child, [0, 0, 255, 64, 100, 64]);
}

#[test]
fn dialog_input_reversed_selection_and_partial_preedit_backspace() {
    let mut req = nsh_core::DialogInput::default();
    req.text = "hello".into();
    let mut state = dialog_policy::DialogInputState::from_request(&req);
    state.select_bytes(4, 1);
    assert_eq!(state.selection, 1..4);
    assert!(!state.caret_at_end);
    assert!(state.has_selection());

    // Active preedit "A😀B" at end: Backspace deletes only "B" while keeping preedit.
    state.set_caret_byte(5, false);
    state.replace_and_mark_utf16(None, "A😀B", None);
    assert_eq!(state.value, "helloA😀B");
    assert_eq!(state.byte_to_utf16_offset("helloA😀".len()), 8);
    assert_eq!(state.utf16_range_to_bytes(6..8), 6..10);
    assert_eq!(state.marked_utf16(), Some(5..9));
    state.replace_utf16(Some(8..9), "");
    assert_eq!(state.value, "helloA😀");
    assert_eq!(state.marked_utf16(), Some(5..8));
}

#[allow(dead_code)]
#[path = "../src/services/camera/core.rs"]
mod camera_core;
#[path = "../src/composition.rs"]
mod composition;
#[allow(dead_code)]
#[path = "../src/extensions/core.rs"]
pub mod extension_core;
#[path = "../src/services/location/core.rs"]
mod location_core;
#[path = "../src/services/photos/core.rs"]
mod photos_core;
#[path = "../src/services/push/core.rs"]
mod push_core;
#[path = "../src/services/share/registry.rs"]
mod share_registry;
