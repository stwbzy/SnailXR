//! Golden images of the widget gallery and of the «Rocío» appearances.
//! Hashes cover the raw premultiplied
//! pixels; the renderer is bit-identical across hosts (see README).
//!
//! On mismatch, set `SNAIL_UI_GOLDEN_DIR=<dir>` to write the `.ppm` files,
//! review them, and update the hash below if the change is intended.

use snail_ui::demo::{self, DemoState};
use snail_ui::{
    canvas_hash, encode_ppm, Appearance, Canvas, Color, Language, Panel, Point, PointerInput, Theme,
};

fn render(name: &str, tab: usize, language: Language, pointer: Option<Point>) -> u64 {
    render_themed(name, tab, language, pointer, Theme::default())
}

fn render_themed(
    name: &str,
    tab: usize,
    language: Language,
    pointer: Option<Point>,
    theme: Theme,
) -> u64 {
    let mut panel = Panel::new(1280, 800, theme).unwrap();
    panel.set_language(language);
    let mut state = DemoState {
        tab,
        ..DemoState::default()
    };
    let input = PointerInput {
        position: pointer,
        ..PointerInput::default()
    };
    let outcome = panel.frame(input, |ui| {
        demo::build(ui, &mut state);
    });
    assert!(outcome.repainted);
    save(name, panel.canvas());
    canvas_hash(panel.canvas())
}

/// The languages written by hand. The translated ones have no goldens: correcting a word would
/// change them all.
const WRITTEN: [Language; 2] = [Language::English, Language::Spanish];

fn save(name: &str, canvas: &Canvas) {
    if let Some(directory) = std::env::var_os("SNAIL_UI_GOLDEN_DIR") {
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join(format!("{name}.ppm")),
            encode_ppm(canvas, Color::hex(0x404040)),
        )
        .unwrap();
    }
}

fn rocio(appearance: Appearance) -> u64 {
    let canvas = snail_ui::demo::rocio(appearance);
    let name = format!("rocio_{}", appearance.key());
    save(&name, &canvas);
    canvas_hash(&canvas)
}

fn check(name: &str, actual: u64, expected: u64) {
    assert_eq!(
        actual, expected,
        "{name}: golden hash changed to {actual:#018x}; render with SNAIL_UI_GOLDEN_DIR, review, update"
    );
}

#[test]
fn connect_screen_english() {
    check(
        "connect_en",
        render("connect_en", 0, Language::English, None),
        CONNECT_EN,
    );
}

#[test]
fn stream_screen_spanish() {
    check(
        "stream_es",
        render("stream_es", 1, Language::Spanish, None),
        STREAM_ES,
    );
}

#[test]
fn general_screen_with_progress_ring() {
    check(
        "general_en",
        render("general_en", 6, Language::English, None),
        GENERAL_EN,
    );
}

#[test]
fn hover_changes_pixels() {
    // Pointer over the "Stream" tab of the Connect screen.
    let hovered = render(
        "connect_en_hover",
        0,
        Language::English,
        Some(Point::new(100.0, 185.0)),
    );
    check("connect_en_hover", hovered, CONNECT_EN_HOVER);
    assert_ne!(hovered, CONNECT_EN);
}

#[test]
fn rocio_liquid_in_every_appearance() {
    for (appearance, expected) in [
        (Appearance::Nacar, ROCIO_NACAR),
        (Appearance::FrutigerAereo, ROCIO_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, ROCIO_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, ROCIO_PINK_BUBBLEGUM),
    ] {
        check(
            &format!("rocio_{}", appearance.key()),
            rocio(appearance),
            expected,
        );
    }
}

/// The «Gota» layer scene: CPU reference of the shader (BUB-5). The GPU test
/// in snail-openxr-client compares the shader against this same scene.
#[test]
fn rocio_scene_in_every_appearance() {
    for (appearance, expected) in [
        (Appearance::Nacar, SCENE_NACAR),
        (Appearance::FrutigerAereo, SCENE_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, SCENE_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, SCENE_PINK_BUBBLEGUM),
    ] {
        let (scene, atlas) = demo::rocio_scene(appearance, 0.0);
        let (width, height) = demo::ROCIO_SIZE;
        let mut canvas = Canvas::new(width, height);
        canvas.goo_scene(&scene, &atlas);
        let name = format!("scene_{}", appearance.key());
        save(&name, &canvas);
        check(&name, canvas_hash(&canvas), expected);
    }
}

#[test]
fn light_appearances_theme_the_widgets() {
    let nacar = render_themed(
        "stream_nacar",
        1,
        Language::English,
        None,
        Appearance::Nacar.theme(),
    );
    assert_eq!(
        nacar,
        render("stream_en", 1, Language::English, None),
        "Nácar is the current theme"
    );
    for (appearance, expected) in [
        (Appearance::FrutigerAereo, STREAM_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, STREAM_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, STREAM_PINK_BUBBLEGUM),
    ] {
        let name = format!("stream_{}", appearance.key());
        check(
            &name,
            render_themed(&name, 1, Language::English, None, appearance.theme()),
            expected,
        );
    }
}

#[test]
fn appearances_with_their_fonts() {
    for (appearance, expected) in [
        (Appearance::Nacar, FONTS_NACAR),
        (Appearance::FrutigerAereo, FONTS_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, FONTS_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, FONTS_PINK_BUBBLEGUM),
    ] {
        let name = format!("fonts_{}", appearance.key());
        let mut panel = Panel::with_appearance(1280, 800, appearance).unwrap();
        let mut state = DemoState {
            tab: 1,
            ..DemoState::default()
        };
        panel.frame(PointerInput::default(), |ui| {
            demo::build(ui, &mut state);
        });
        save(&name, panel.canvas());
        check(&name, canvas_hash(panel.canvas()), expected);
    }
}

#[test]
fn icons_in_every_appearance() {
    for (appearance, expected) in [
        (Appearance::Nacar, ICONS_NACAR),
        (Appearance::FrutigerAereo, ICONS_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, ICONS_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, ICONS_PINK_BUBBLEGUM),
    ] {
        let name = format!("icons_{}", appearance.key());
        let canvas = snail_ui::demo::icon_sheet(appearance);
        save(&name, &canvas);
        check(&name, canvas_hash(&canvas), expected);
    }
}

#[test]
fn text_roles_in_every_appearance() {
    for (appearance, expected) in [
        (Appearance::Nacar, TYPE_NACAR),
        (Appearance::FrutigerAereo, TYPE_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, TYPE_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, TYPE_PINK_BUBBLEGUM),
    ] {
        let name = format!("type_{}", appearance.key());
        let canvas = snail_ui::demo::type_specimen(appearance);
        save(&name, &canvas);
        check(&name, canvas_hash(&canvas), expected);
    }
}

#[test]
fn lens_skeleton_in_every_appearance_in_english_and_spanish() {
    let (width, height) = demo::LENS_SKELETON_SIZE;
    for (appearance, expected) in [
        (Appearance::Nacar, SKELETON_NACAR),
        (Appearance::FrutigerAereo, SKELETON_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, SKELETON_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, SKELETON_PINK_BUBBLEGUM),
    ] {
        for (language, expected) in WRITTEN.into_iter().zip(expected) {
            let name = format!("skeleton_{}_{}", appearance.key(), language.code());
            let mut panel = Panel::with_appearance(width, height, appearance).unwrap();
            panel.set_language(language);
            panel.frame(PointerInput::default(), demo::lens_skeleton);
            save(&name, panel.canvas());
            check(&name, canvas_hash(panel.canvas()), expected);
        }
    }
}

#[test]
fn gota_controls_in_every_appearance_in_english_and_spanish() {
    let (width, height) = demo::LENS_SKELETON_SIZE;
    for (appearance, expected) in [
        (Appearance::Nacar, GOTA_NACAR),
        (Appearance::FrutigerAereo, GOTA_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, GOTA_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, GOTA_PINK_BUBBLEGUM),
    ] {
        for (language, expected) in WRITTEN.into_iter().zip(expected) {
            let name = format!("gota_{}_{}", appearance.key(), language.code());
            let mut panel = Panel::with_appearance(width, height, appearance).unwrap();
            panel.set_language(language);
            let mut state = demo::GotaState::default();
            panel.frame(PointerInput::default(), |ui| {
                demo::gota_controls(ui, &mut state)
            });
            save(&name, panel.canvas());
            check(&name, canvas_hash(panel.canvas()), expected);
        }
    }
}

#[test]
fn instrumento_controls_in_every_appearance_in_english_and_spanish() {
    let (width, height) = demo::LENS_SKELETON_SIZE;
    for (appearance, expected) in [
        (Appearance::Nacar, INSTRUMENTO_NACAR),
        (Appearance::FrutigerAereo, INSTRUMENTO_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, INSTRUMENTO_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, INSTRUMENTO_PINK_BUBBLEGUM),
    ] {
        for (language, expected) in WRITTEN.into_iter().zip(expected) {
            let name = format!("instrumento_{}_{}", appearance.key(), language.code());
            let mut panel = Panel::with_appearance(width, height, appearance).unwrap();
            panel.set_language(language);
            let mut state = demo::InstrumentoState::default();
            panel.frame(PointerInput::default(), |ui| {
                demo::instrumento_controls(ui, &mut state)
            });
            save(&name, panel.canvas());
            check(&name, canvas_hash(panel.canvas()), expected);
        }
    }
}

#[test]
fn pulso_live_in_every_appearance_in_english_and_spanish() {
    let (width, height) = demo::LENS_SKELETON_SIZE;
    let samples = demo::demo_latency_samples();
    for (appearance, expected) in [
        (Appearance::Nacar, PULSO_NACAR),
        (Appearance::FrutigerAereo, PULSO_FRUTIGER_AEREO),
        (Appearance::CreamBubbles, PULSO_CREAM_BUBBLES),
        (Appearance::PinkBubblegum, PULSO_PINK_BUBBLEGUM),
    ] {
        for (language, expected) in WRITTEN.into_iter().zip(expected) {
            let name = format!("pulso_{}_{}", appearance.key(), language.code());
            let mut panel = Panel::with_appearance(width, height, appearance).unwrap();
            panel.set_language(language);
            panel.frame(PointerInput::default(), |ui| demo::pulso_live(ui, &samples));
            save(&name, panel.canvas());
            check(&name, canvas_hash(panel.canvas()), expected);
        }
    }
}

const CONNECT_EN: u64 = 0x6d42_a0de_29df_240f;
const STREAM_ES: u64 = 0xd80c_f5a7_768a_0d10;
const GENERAL_EN: u64 = 0x1316_9dd2_1adf_d618;
const CONNECT_EN_HOVER: u64 = 0xbd0a_4577_0352_a52e;
const SCENE_NACAR: u64 = 0xc871_a482_00fd_a329;
const SCENE_FRUTIGER_AEREO: u64 = 0x4b2d_31f8_ee21_a674;
const SCENE_CREAM_BUBBLES: u64 = 0x3b08_8d68_2fdb_38bf;
const SCENE_PINK_BUBBLEGUM: u64 = 0xd105_1f10_f04f_c067;
const ROCIO_NACAR: u64 = 0xe47d_fb70_a2a2_5d76;
const ROCIO_FRUTIGER_AEREO: u64 = 0x4a6a_4e50_c5de_1075;
const ROCIO_CREAM_BUBBLES: u64 = 0x2db6_44f7_9ac3_1232;
const ROCIO_PINK_BUBBLEGUM: u64 = 0x21dd_23cc_bd8c_39ff;
const STREAM_FRUTIGER_AEREO: u64 = 0x8858_d2eb_e566_9213;
const STREAM_CREAM_BUBBLES: u64 = 0xe05d_fba4_995b_86d5;
const STREAM_PINK_BUBBLEGUM: u64 = 0xa650_66b8_b281_5899;
const FONTS_NACAR: u64 = 0x058e_62d5_73b5_e137;
const FONTS_FRUTIGER_AEREO: u64 = 0xa0a7_3e52_8a28_03dd;
const FONTS_CREAM_BUBBLES: u64 = 0x1370_a762_def2_a131;
const FONTS_PINK_BUBBLEGUM: u64 = 0xd0aa_aa7e_dd25_b9df;
const ICONS_NACAR: u64 = 0x3694_179e_24f0_c323;
const ICONS_FRUTIGER_AEREO: u64 = 0x8a1e_7fed_3ebb_74fd;
const ICONS_CREAM_BUBBLES: u64 = 0xcc3b_a6ce_7fcb_a1a3;
const ICONS_PINK_BUBBLEGUM: u64 = 0x3b7f_deb7_cb69_b6a5;
const TYPE_NACAR: u64 = 0x7df0_1ce8_97a8_f96e;
const TYPE_FRUTIGER_AEREO: u64 = 0xab1f_8308_37db_ebdc;
const TYPE_CREAM_BUBBLES: u64 = 0xa03b_020a_52ea_07b1;
const TYPE_PINK_BUBBLEGUM: u64 = 0xbd2b_ca6f_6f39_52a3;
const SKELETON_NACAR: [u64; 2] = [0x727f_c046_1f3a_5429, 0x9a0c_7d34_13cf_d870];
const SKELETON_FRUTIGER_AEREO: [u64; 2] = [0x9138_cc9c_4412_7dd6, 0xa7c6_c731_5d93_caa6];
const SKELETON_CREAM_BUBBLES: [u64; 2] = [0x7fb0_b243_e6e2_7bb0, 0x7823_bb9a_cad8_73dc];
const SKELETON_PINK_BUBBLEGUM: [u64; 2] = [0x3ac5_b7cd_a4e0_3854, 0x8526_59bc_bdf3_50c1];
const GOTA_NACAR: [u64; 2] = [0xdaca_0982_4138_d6a1, 0xaf41_ce7e_ea80_5c7a];
const GOTA_FRUTIGER_AEREO: [u64; 2] = [0x95ca_4c94_b04e_6622, 0xd989_a0dd_f0b1_594c];
const GOTA_CREAM_BUBBLES: [u64; 2] = [0xd014_e0a9_a206_9ede, 0x0090_88da_01d6_83a2];
const GOTA_PINK_BUBBLEGUM: [u64; 2] = [0x7533_0029_b8fa_0d26, 0x7076_9133_8e15_138d];
const INSTRUMENTO_NACAR: [u64; 2] = [0xba3f_9707_02bd_dfa0, 0xfeed_fa14_25c5_7741];
const INSTRUMENTO_FRUTIGER_AEREO: [u64; 2] = [0x337b_7c65_d867_e030, 0xa54a_8312_4afe_e140];
const INSTRUMENTO_CREAM_BUBBLES: [u64; 2] = [0x4811_5a5d_b9b6_a144, 0xe77b_3835_8bfc_3661];
const INSTRUMENTO_PINK_BUBBLEGUM: [u64; 2] = [0xb401_9241_a9ea_f326, 0x23d2_1167_43c2_8421];
const PULSO_NACAR: [u64; 2] = [0x2e00_fbe9_65b4_3655, 0x7220_0b6c_dc62_e72d];
const PULSO_FRUTIGER_AEREO: [u64; 2] = [0xa281_5ef2_be5a_8b3d, 0x7084_27c0_01b9_2e65];
const PULSO_CREAM_BUBBLES: [u64; 2] = [0xcd0a_8547_4ad5_6a95, 0x7ca6_c194_38a0_726a];
const PULSO_PINK_BUBBLEGUM: [u64; 2] = [0x2659_0b4d_fa2e_118f, 0xc1d8_6018_dc53_d6fc];
