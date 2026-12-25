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

#[path = "../src/hap/mod.rs"]
mod hap;

#[path = "../src/services/speech/registry.rs"]
mod speech_registry;

#[path = "../src/web_evaluation.rs"]
mod web_evaluation;

#[path = "../src/services/executor.rs"]
mod executor;

#[path = "../src/services/net/transport.rs"]
mod transport;
