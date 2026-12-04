//! The F1 menu in its new look (the default; `DARNER_MENU_STYLE=classic` keeps the box): the whole
//! picture in a plum gradient, seven tabs along the top, the rows
//! of the tab on the left and what the row picked does on the right, in English or Spanish
//! (`DARNER_MENU_LANGUAGE=es`; in Chinese the rows and help come from the message keys). The rows, their values and what changing them does are the menu's
//! (`ITEMS`, `Menu::change_and_save`); this file only says which tab and section a row is in,
//! what it is called, and how it all looks.
//!
//! Drawn on the processor into a picture the size of the screen (`font.rs`'s canvas: Windows' own
//! Segoe UI and Bahnschrift) only when something changes, and blended over the game by each
//! pixel's alpha (`overlay.rs`): the background as see-through as `DARNER_MENU_SEE` says, the
//! text and the controls solid. The layout is that of a 1920 x 1080 reference, scaled by the
//! picture's height (by its width where the picture is narrower than 16:9) and kept in a
//! 16:9 area in the middle; the background fills the whole picture.

use super::*;

/// How much of the game shows through the menu's background, in percent (`DARNER_MENU_SEE`).
pub(super) const SEE: &str = "DARNER_MENU_SEE";
/// The size of the menu's text and button prompts (`DARNER_MENU_TEXT`): unset is small.
pub(super) const TEXT: &str = "DARNER_MENU_TEXT";

fn text_scale(value: &str) -> f32 {
    match value {
        "medium" => 1.12,
        "large" => 1.25,
        "xlarge" => 1.4,
        _ => 1.0,
    }
}
/// The see-through when the row is not set.
const SEE_DEFAULT: f32 = 20.0;

/// A line of a tab: a setting (one of `ITEMS`), or an action (one of `ACTIONS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    Var(&'static str),
    Action(usize),
}
use Entry::{Action as A, Var as V};

/// A section of a tab: its title (none: the tab's own name), then its lines.
struct Section {
    en: &'static str,
    es: &'static str,
    rows: &'static [Entry],
}

struct Tab {
    en: &'static str,
    es: &'static str,
    sections: &'static [Section],
}

const fn sec(en: &'static str, es: &'static str, rows: &'static [Entry]) -> Section {
    Section { en, es, rows }
}

/// The seven tabs, their sections and lines, in the order shown. Every setting of `ITEMS` but
/// PAGE is in one of them (`every_setting_is_in_one_tab`).
#[rustfmt::skip]
const TABS: &[Tab] = &[
    Tab { en: "DISPLAY", es: "PANTALLA", sections: &[
        sec("", "", &[V("DARNER_FULLSCREEN"), V(X_RES), V(S_OUT), V(ASPECT), V("DARNER_MENU_FPS"), V("DARNER_HDR"), V("DARNER_SKIP_BINK")]),
        sec("MENU", "MENÚ", &[V(LANGUAGE), V(STYLE), V(TEXT), V(SEE)]),
    ] },
    Tab { en: "GRAPHICS", es: "GRÁFICOS", sections: &[
        sec("IMAGE QUALITY", "CALIDAD DE IMAGEN", &[V(PRESET), V(CONSOLE), V(S_RES), V(DLSS), V("DARNER_DLSS_PRESET"), V(SHARPEN), V(SHARPENER), V("DARNER_TEXTURE_QUALITY"), V(MIP_BIAS)]),
        sec("LIGHTING AND REFLECTIONS", "ILUMINACIÓN Y REFLEJOS", &[V(RT), V("DARNER_AMBIENT"), V("DARNER_SHADOW_LIFT"), V("DARNER_EXPOSURE"), V("DARNER_PROBE_NEUTRAL"), V("DARNER_AMBIENT_SPECULAR"), V("DARNER_WATER_LIGHT")]),
        sec("EFFECTS AND UPDATES", "EFECTOS Y ACTUALIZACIONES", &[V("DARNER_AMBIENT_AIR"), V("DARNER_LEAVE_OUT"), V("DARNER_PAINTED_EVERY")]),
        sec("SCREEN EFFECTS", "EFECTOS DE PANTALLA", &[
            V("DARNER_NO_VIGNETTE"), V("DARNER_NO_AIM_VIGNETTE"), V("DARNER_NO_SCREEN_GRADIENT"), V("DARNER_NO_SCREEN_OVERLAY"),
            V("DARNER_NO_DOF"), V("DARNER_NO_LENS_FLARE"),
        ]),
    ] },
    Tab { en: "FRAME GENERATION", es: "GENERACIÓN DE FOTOGRAMAS", sections: &[
        sec("", "", &[V("DARNER_MENU_FG_TYPE"), V(FRAMEGEN), V(REFLEX), V("DARNER_MOVIE_GATE")]),
        sec("COMPATIBILITY MODS", "MODS DE COMPATIBILIDAD", &[V(MFG), V(FORCE_MFG)]),
    ] },
    Tab { en: "HUD AND STATS", es: "HUD Y ESTADÍSTICAS", sections: &[
        sec("ON-SCREEN INDICATORS", "INDICADORES EN PANTALLA", &[V("DARNER_FPS_LINE"), V("DARNER_ADVISOR"), V(HUD_SIDE)]),
        sec("STATS PANEL (F3)", "PANEL DE ESTADÍSTICAS (F3)", &[V("DARNER_PANEL"), V("DARNER_PANEL_SEE")]),
        sec("SECTIONS SHOWN IN F3", "SECCIONES VISIBLES EN F3", &[
            V("DARNER_PANEL_FPS"), V("DARNER_PANEL_GPU"), V("DARNER_PANEL_GRAPHS"), V("DARNER_PANEL_COST"), V("DARNER_PANEL_MEMORY"),
            V("DARNER_PANEL_CPU"), V("DARNER_PANEL_SPECS"), V("DARNER_PANEL_GAME"), V("DARNER_PANEL_PICTURE"),
        ]),
    ] },
    Tab { en: "CONTROLS", es: "CONTROLES", sections: &[
        sec("DEVICE AND KEYBOARD", "DISPOSITIVO Y TECLADO", &[V("DARNER_CONTROLS"), V(BINDS), V("DARNER_IME_ENGLISH")]),
        sec("MOUSE", "RATÓN", &[V("DARNER_MOUSE_CAPTURE"), V("DARNER_MNK")]),
        sec("CAMERA AND MAP", "CÁMARA Y MAPA", &[V("DARNER_VEHICLE_AUTO_CENTER"), V("DARNER_KEY_STICK_MENU")]),
    ] },
    Tab { en: "TOOLS", es: "HERRAMIENTAS", sections: &[
        sec("SHADERS", "SHADERS", &[A(PRELOAD), V(PRELOAD_JOBS), A(CLEAR)]),
        sec("SAVED GAMES", "PARTIDAS GUARDADAS", &[A(EXPORT), A(IMPORT)]),
        sec("FOLDERS", "CARPETAS", &[V(HOME_ROW), V(CACHE_ROW)]),
        sec("GAME AND SETTINGS", "JUEGO Y AJUSTES", &[A(AUTO), A(SAVE_RESTART), A(SAVE_QUIT), A(RESET)]),
    ] },
    Tab { en: "ADVANCED", es: "AVANZADO", sections: &[
        sec("GPU AND VIDEO MEMORY", "GPU Y MEMORIA DE VÍDEO", &[V(ADAPTER), V("DARNER_VRAM_BUDGET_MB"), V("DARNER_INPLACE_VIEW")]),
        sec("TEXTURES AND TRANSFERS", "TEXTURAS Y TRANSFERENCIAS", &[V("DARNER_SOFT_VIEWS"), V("DARNER_TEXTURE_NO_WAIT"), V("DARNER_WC_NO_BACK"), V("DARNER_CARD_BUFFERS_MIN_KB")]),
        sec("CONSTANTS AND SYNC", "CONSTANTES Y SINCRONIZACIÓN", &[V("DARNER_PLACED_FILLS"), V("DARNER_PORT_CONSTANTS"), V("DARNER_NARROW_BARRIERS"), V("DARNER_ASYNC_SUBMIT")]),
        sec("DRAW PROCESSING", "PROCESAMIENTO DE DIBUJO", &[V("DARNER_INDIRECT_BATCH"), V("DARNER_EARLY_DEPTH")]),
        sec("INTERNAL OPTIONS", "OPCIONES INTERNAS", &[V("DARNER_RELAY"), V("DARNER_CARD_STEPS"), V("DARNER_THIN"), V("DARNER_JOIN_PARTS")]),
    ] },
];

/// The actions that ask before they run (they close the game, or delete something).
const ASKED: [usize; 5] = [PRELOAD, CLEAR, RESET, SAVE_RESTART, SAVE_QUIT];

/// The menu's row number of a line: an item's index, or `ITEMS.len()` and on for an action.
fn row_of(entry: Entry) -> Option<usize> {
    match entry {
        Entry::Var(var) => ITEMS.iter().position(|i| i.var == var),
        Entry::Action(a) => Some(ITEMS.len() + a),
    }
}

/// What the new look keeps of the menu while it is open: the tab, the row picked on each tab,
/// how far each tab's list is scrolled, an action waiting for its confirmation, and the picture's
/// buffers and its last background.
pub(super) struct State {
    tab: usize,
    picked: [Option<usize>; 7],
    scroll: [f32; 7],
    /// An action asked about, and whether its own button (not Cancel) is picked.
    confirm: Option<(usize, bool)>,
    /// The last input came from a pad: its buttons are shown at the foot.
    pad: bool,
    buffers: Option<Buffers>,
    failed_at: Option<(DXGI_FORMAT, (u32, u32))>,
    /// Drawings in a row that made no picture ([`MOST_MISSES`]: the classic box).
    misses: u8,
    /// Where the tabs, rows and buttons were drawn, for the mouse.
    hits: Vec<(Rect, Hit)>,
    /// The background last drawn (the gradient), by its size and see-through.
    background: Option<((u32, u32, u8), Vec<u8>)>,
    /// Since when F / Y is held (the ring fills), whether that hold already asked, and
    /// whether the reset of the tab is being asked.
    hold: Option<std::time::Instant>,
    hold_done: bool,
    ask_reset: bool,
}

/// How long F / Y is held to ask to reset the tab.
const HOLD_RESET: std::time::Duration = std::time::Duration::from_millis(1200);

impl State {
    pub(super) fn new() -> State {
        State { tab: 0, picked: [None; 7], scroll: [0.0; 7], confirm: None, pad: false, buffers: None, failed_at: None, misses: 0, hits: Vec::new(), background: None, hold: None, hold_done: false, ask_reset: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Rect {
    fn holds(&self, (x, y): (u32, u32)) -> bool {
        let (x, y) = (x as f32, y as f32);
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

/// What is under the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Tab(usize),
    /// A row (the menu's row number, or an index of the list open), and whether a click there
    /// steps forward (else back).
    Row(usize, bool),
    Cancel,
    Confirm,
}

// ---------------------------------------------------------------------------------------------
// Words.

/// A tab's name.
fn tab_name(tab: usize, es: bool) -> &'static str {
    if es { TABS[tab].es } else { TABS[tab].en }
}

/// The language picked in the menu is Chinese ([`Menu::look_language`] sets it at each paint):
/// the message keys are read from its catalog at once, not after a restart.
static CHINESE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn chinese() -> bool {
    CHINESE.load(Ordering::Relaxed)
}

/// A message key (`menu.`...) in the language picked in the menu; other text as it is.
fn menu_words(text: &str) -> &str {
    if text.starts_with("menu.") { darner_core::i18n::text_in(if chinese() { "zh-CN" } else { "en" }, text) } else { text }
}

/// A row's name as shown: in Chinese the menu's own translated name where it has one, else
/// [`label`].
fn row_name(item: &Item, es: bool) -> String {
    if !es && chinese() && item.label.starts_with("menu.") {
        return menu_words(item.label).to_owned();
    }
    label(item.var, es).to_owned()
}

/// A setting's name in the new look.
fn label(var: &str, es: bool) -> &'static str {
    let (en, sp) = match var {
        PRESET => ("Quality preset", "Perfil de calidad"),
        X_RES => ("Output resolution", "Resolución de salida"),
        S_OUT => ("Output resolution", "Resolución de salida"),
        S_RES => ("Game render resolution", "Resolución interna del juego"),
        CONSOLE => ("Console profile", "Perfil de consola"),
        "DARNER_ADVISOR" => ("Show what limits FPS (F2)", "Mostrar qué limita los FPS (F2)"),
        DLSS => ("DLSS mode", "Modo DLSS"),
        FRAMEGEN => ("Multiplier", "Multiplicador"),
        "DARNER_MENU_FG_TYPE" => ("Technology", "Tecnología"),
        "DARNER_MOVIE_GATE" => ("Pause in cutscenes", "Pausar en cinemáticas"),
        MFG => ("MFG Unlocker (RTX 20/30)", "MFG Unlocker (RTX 20/30)"),
        FORCE_MFG => ("Force ×3 on RTX 40", "Forzar ×3 en RTX 40"),
        "DARNER_MENU_FPS" => ("FPS limit", "Límite de FPS"),
        "DARNER_FPS_LINE" => ("Show FPS line", "Mostrar línea de FPS"),
        HUD_SIDE => ("FPS and stats position", "Posición de FPS y estadísticas"),
        "DARNER_PANEL" => ("Show F3 panel", "Mostrar panel F3"),
        "DARNER_PANEL_SEE" => ("Background transparency", "Transparencia del fondo"),
        "DARNER_PANEL_FPS" => ("FPS and frame time", "FPS y tiempo de fotograma"),
        "DARNER_PANEL_GAME" => ("Console and build", "Consola y versión"),
        "DARNER_PANEL_PICTURE" => ("Resolution, DLSS and ray tracing", "Resolución, DLSS y trazado de rayos"),
        "DARNER_PANEL_GPU" => ("GPU time and draw calls", "Tiempo de GPU y llamadas de dibujado"),
        "DARNER_PANEL_MEMORY" => ("Game RAM and VRAM", "RAM y VRAM del juego"),
        "DARNER_PANEL_CPU" => ("CPU use and free RAM", "Uso de CPU y RAM libre"),
        "DARNER_PANEL_SPECS" => ("PC specs", "Especificaciones del PC"),
        "DARNER_PANEL_GRAPHS" => ("Graphs", "Gráficas"),
        "DARNER_PANEL_COST" => ("Panel cost", "Coste del panel"),
        "DARNER_FULLSCREEN" => ("Borderless fullscreen", "Pantalla completa sin bordes"),
        "DARNER_HDR" => ("HDR (turn on Windows HDR)", "HDR (activa el HDR de Windows)"),
        "DARNER_CONTROLS" => ("Input device", "Dispositivo de entrada"),
        "DARNER_MOUSE_CAPTURE" => ("Capture mouse", "Capturar ratón"),
        "DARNER_MNK" => ("Use mouse and keyboard", "Usar ratón con teclado"),
        BINDS => ("Key bindings", "Asignación de teclas"),
        "DARNER_VEHICLE_AUTO_CENTER" => ("Auto-center the camera when driving", "Autocentrar la cámara al conducir"),
        "DARNER_KEY_STICK_MENU" => ("Map scroll speed with keys", "Velocidad del mapa con teclas"),
        "DARNER_IME_ENGLISH" => ("English keyboard layout", "Distribución de teclado inglesa"),
        ADAPTER => ("GPU", "GPU"),
        "DARNER_DLSS_PRESET" => ("DLSS model", "Modelo DLSS"),
        SHARPEN => ("Sharpening", "Nitidez"),
        SHARPENER => ("Sharpening filter", "Filtro de nitidez"),
        "DARNER_AMBIENT" => ("Light estimate", "Estimación de luz"),
        "DARNER_SHADOW_LIFT" => ("Gray shadow lift", "Elevación de sombras grises"),
        "DARNER_PROBE_NEUTRAL" => ("Neutral probe light", "Luz neutra de sondas"),
        "DARNER_AMBIENT_SPECULAR" => ("Reflection estimate", "Estimación de reflejos"),
        "DARNER_AMBIENT_AIR" => ("Fog cap", "Límite de niebla"),
        RT => ("Ray tracing", "Trazado de rayos"),
        "DARNER_WATER_LIGHT" => ("Water lighting", "Iluminación del agua"),
        ASPECT => ("Aspect ratio", "Relación de aspecto"),
        "DARNER_EXPOSURE" => ("Exposure", "Exposición"),
        "DARNER_NO_VIGNETTE" => ("Vignette", "Viñeta"),
        "DARNER_NO_AIM_VIGNETTE" => ("Aim and speed vignette", "Viñeta al apuntar y a velocidad"),
        "DARNER_NO_SCREEN_GRADIENT" => ("Dark screen edges", "Bordes oscuros de pantalla"),
        "DARNER_NO_SCREEN_OVERLAY" => ("Screen overlay", "Capa sobre la pantalla"),
        "DARNER_NO_DOF" => ("Depth of field", "Profundidad de campo"),
        "DARNER_NO_LENS_FLARE" => ("Lens flare", "Destellos de lente"),
        "DARNER_LEAVE_OUT" => ("Face relocation and heat haze", "Reubicación de caras y calima de calor"),
        "DARNER_EARLY_DEPTH" => ("Early depth test", "Early depth test"),
        "DARNER_WC_NO_BACK" => ("Skip big copy-backs", "Omitir copias grandes de vuelta"),
        "DARNER_INPLACE_VIEW" => ("GPU access to game memory", "Acceso de la GPU a la memoria del juego"),
        "DARNER_VRAM_BUDGET_MB" => ("VRAM limit", "Límite de VRAM"),
        "DARNER_SOFT_VIEWS" => ("Soft views", "Vistas suaves"),
        "DARNER_TEXTURE_NO_WAIT" => ("Textures without waiting", "Texturas sin espera"),
        "DARNER_TEXTURE_QUALITY" => ("Texture quality", "Calidad de texturas"),
        "DARNER_PAINTED_EVERY" => ("Texture repainting", "Repintado de texturas"),
        "DARNER_RELAY" => ("Relay", "Relay"),
        "DARNER_CARD_STEPS" => ("Card steps", "Card steps"),
        "DARNER_PLACED_FILLS" => ("Constants after placed copies", "Constantes tras copias colocadas"),
        "DARNER_NARROW_BARRIERS" => ("Narrow GPU barriers", "Barreras GPU estrechas"),
        "DARNER_INDIRECT_BATCH" => ("Indirect batch", "Indirect batch"),
        "DARNER_CARD_BUFFERS_MIN_KB" => ("Buffer compare threshold (KB)", "Umbral de comparación de buffers (KB)"),
        "DARNER_PORT_CONSTANTS" => ("Constants heap in place", "Heap de constantes en su sitio"),
        "DARNER_THIN" => ("Thin lists", "Listas finas"),
        "DARNER_JOIN_PARTS" => ("Join parts", "Join parts"),
        "DARNER_ASYNC_SUBMIT" => ("Async submit", "Async submit"),
        HOME_ROW => ("Darner folder", "Carpeta de Darner"),
        CACHE_ROW => ("Shader cache folder", "Carpeta de la caché de shaders"),
        LANGUAGE => ("Language", "Idioma"),
        STYLE => ("Menu style", "Estilo del menú"),
        REFLEX => ("NVIDIA Reflex", "NVIDIA Reflex"),
        "DARNER_SKIP_BINK" => ("Skip intro videos", "Saltar vídeos de inicio"),
        PRELOAD_JOBS => ("Preload threads", "Hilos de la precarga"),
        MIP_BIAS => ("Texture LOD bias", "Sesgo de detalle de texturas (LOD)"),
        TEXT => ("Interface text size", "Tamaño del texto de la interfaz"),
        SEE => ("Menu background transparency", "Transparencia del fondo del menú"),
        _ => ("", ""),
    };
    if es { sp } else { en }
}

/// An action's name, what it does, what its confirmation says, and its button.
fn action_words(action: usize, es: bool) -> (&'static str, &'static str, &'static str, &'static str) {
    let (en, sp) = match action {
        PRELOAD => (
            ("Preload shaders", "Makes every shader ahead, then starts the game again. It takes a while, maybe a long time on some PCs. A later update of Darner may need a new preload.",
             "The game will save the settings, close, make every shader and then start again.", "PRELOAD"),
            ("Precargar shaders", "Prepara todos los shaders por adelantado y vuelve a arrancar el juego. Tarda un rato, en algunos equipos bastante. Una actualización de Darner puede pedir una precarga nueva.",
             "El juego guardará los ajustes, se cerrará, preparará todos los shaders y volverá a arrancar.", "PRECARGAR"),
        ),
        CLEAR => (
            ("Clear shader cache", "Deletes the shaders and pipelines made so far and restarts. The first start after it may miss parts of the picture: start once more, or preload shaders. Saves are kept.",
             "The game will close, delete the shaders and pipelines made so far and start again. They will have to be made again.", "CLEAR CACHE"),
            ("Borrar caché de shaders", "Elimina la caché de shaders y pipelines y reinicia. El juego tendrá que volver a generarla: el primer arranque puede mostrar partes sin dibujar. Las partidas se conservan.",
             "El juego se cerrará, borrará los shaders y pipelines hechos hasta ahora y volverá a arrancar. Habrá que volver a generarlos.", "BORRAR CACHÉ"),
        ),
        EXPORT => (
            ("Export save", "Makes a zip of your save in Saves, in the game's folder. Send that zip to share it. Your save stays as it is; game settings are left out.", "", ""),
            ("Exportar partida", "Crea un zip de tu partida en la carpeta Saves del juego para compartirla. Tu partida no cambia y los ajustes del juego no se incluyen.", "", ""),
        ),
        IMPORT => (
            ("Import save", "Put a save zip into Saves, in the game's folder, then pick it from the list. Your old save is zipped first, so it is kept.", "", ""),
            ("Importar partida", "Copia el zip de una partida en la carpeta Saves del juego y elígelo de la lista. Antes se guarda un zip de tu partida actual, así que no se pierde.", "", ""),
        ),
        AUTO => (
            ("Auto-detect again", "Sets every setting again from this PC: its card, video memory, RAM and monitor. Each change is listed, with undo.", "", ""),
            ("Detectar de nuevo", "Vuelve a elegir cada ajuste según este PC: su tarjeta, memoria de vídeo, RAM y monitor. Cada cambio se muestra en una lista, con deshacer.", "", ""),
        ),
        RESET => (
            ("Reset settings", "Deletes your saved settings: the defaults come back at the next start. Your game saves are kept.",
             "Your saved settings will be deleted and the defaults will be used from the next start. Game saves are kept.", "RESET"),
            ("Restablecer ajustes", "Borra los ajustes guardados: en el próximo arranque vuelven los valores predeterminados. Tus partidas se conservan.",
             "Se borrarán tus ajustes guardados y se usarán los predeterminados desde el próximo arranque. Las partidas se conservan.", "RESTABLECER"),
        ),
        SAVE_RESTART => (
            ("Restart the game", "Saves these settings and starts the game again with them. Progress since your last game save is lost.",
             "The game will close and start again with these settings. Progress since your last game save is lost.", "RESTART"),
            ("Reiniciar el juego", "Guarda estos ajustes y vuelve a arrancar el juego con ellos. Se pierde lo jugado desde tu último guardado.",
             "El juego se cerrará y volverá a arrancar con estos ajustes. Se pierde lo jugado desde tu último guardado.", "REINICIAR"),
        ),
        SAVE_QUIT => (
            ("Close the game", "Saves these settings and closes the game. Progress since your last game save is lost.",
             "The game will close. Progress since your last game save is lost.", "CLOSE GAME"),
            ("Cerrar el juego", "Guarda estos ajustes y cierra el juego. Se pierde lo jugado desde tu último guardado.",
             "El juego se cerrará. Se pierde lo jugado desde tu último guardado.", "CERRAR JUEGO"),
        ),
        _ => (("Close", "", "", ""), ("Cerrar", "", "", "")),
    };
    if es { sp } else { en }
}

/// What a setting does, in Spanish (the English is the menu's own, `about_item`).
fn help_es(var: &str) -> &'static str {
    match var {
        MIP_BIAS => "Suma al sesgo de detalle de texturas del juego. Negativo: más nítido, puede parpadear. Auto: lo que recomienda NVIDIA para DLSS; suave: un paso menos. Se aplica en parte al momento y del todo al reiniciar.",
        LANGUAGE => "El idioma de Darner: inglés, español o chino. Este menú cambia al momento; los demás textos, al guardar y reiniciar (en español quedan en inglés).",
        PRELOAD_JOBS => "Cuántos hilos usa la precarga de shaders, para dejar libre el resto del PC. Auto: todos para traducir, dos tercios para crear.",
        PRESET => "Ajusta de una vez resolución, consola, DLSS, trazado de rayos y luz: desde máximo rendimiento hasta la mejor imagen. Izquierda y derecha eligen uno; Intro lo aplica. Requiere reiniciar.",
        X_RES => "Elige la resolución de la imagen que se muestra en pantalla. 1920 × 1080 → 2560 × 1440: se dibuja a 1920 × 1080 y se muestra a 2560 × 1440. Menor es más rápido.",
        S_OUT => "El tamaño de la imagen en Series S. Mayor necesita DLSS. 3840 × 2160 puede ir justo o cerrarse en tarjetas de menos de 10 GB.",
        S_RES => "El tamaño al que dibuja el juego; la imagen es de 1920 × 1080. Distinto de 720 necesita DLSS: 720 Quality, 626 Balanced, 540 Performance, 360 Ultra Performance.",
        CONSOLE => "La consola que simula el juego. Series X: más detalle a mayor tamaño. Series S: menos detalle y más rápido en tarjetas pequeñas.",
        "DARNER_ADVISOR" => "Una línea arriba dice qué frena los FPS (la tarjeta, la CPU, shaders aún por preparar) y qué puede ayudar. F2 la muestra u oculta mientras juegas.",
        DLSS => "DLSS (RTX) o FSR 4 (AMD): el juego dibuja una imagen más pequeña que luego se escala. Quality se ve mejor; Performance es más rápido. Desactivado: la imagen tal como la dibuja el juego (con FSR 4: Quality).",
        FRAMEGEN => "Añade fotogramas entre los del juego: movimiento más fluido y algo más de retardo. ×2 muestra el doble. ×3 y más necesitan una RTX 50 (o un mod).",
        "DARNER_MENU_FG_TYPE" => "Qué generación de fotogramas usar: DLSS en RTX 40 y posteriores, o AMD FSR 3 en tarjetas antiguas (solo ×2). Auto elige la que admite tu tarjeta.",
        "DARNER_MOVIE_GATE" => "Pausa la generación de fotogramas mientras el juego reproduce un vídeo. En el mundo el juego lo hace casi cada fotograma, así que puede dejarla apagada todo el tiempo.",
        MFG => "Un mod de terceros: generación de fotogramas DLSS en RTX 20 y 30. Se descarga de su GitHub al activarlo. NVIDIA no lo admite; si el juego falla, apágalo.",
        FORCE_MFG => "RTX 40: ×3 con DLSS a través de MFG Unlocker (un mod). Sin flip metering el ritmo es menos regular que con ×2. Se aplica en el próximo arranque.",
        "DARNER_MENU_FPS" => "Define el máximo de fotogramas por segundo. Bajarlo se aplica al momento; subirlo por encima del valor con el que arrancó el juego, al reiniciar.",
        "DARNER_FPS_LINE" => "La línea de arriba con los FPS y el tiempo de cada fotograma.",
        HUD_SIDE => "Dónde van la línea de FPS y el panel F3: arriba a la izquierda, o a la derecha si el juego muestra algo suyo a la izquierda.",
        "DARNER_PANEL" => "Un panel de datos: tiempos de fotograma, uso de tarjeta y memoria, lo que se omite o se espera. F3 lo muestra u oculta mientras juegas.",
        "DARNER_PANEL_SEE" => "Ajusta la transparencia del fondo del panel F3. Su texto sigue sólido. Cambia al momento.",
        "DARNER_PANEL_FPS" => "FPS, lo que tarda un fotograma y el fotograma más largo reciente (ahí se ven los tirones).",
        "DARNER_PANEL_GAME" => "En qué consola cree el juego que está (Series X o S) y qué versión de Darner es.",
        "DARNER_PANEL_PICTURE" => "El tamaño al que dibuja el juego y el que se muestra, DLSS y su modelo, la generación de fotogramas y qué trazado de rayos funciona.",
        "DARNER_PANEL_GPU" => "Lo que trabaja la GPU en un fotograma y lo que el juego la espera; dibujados por fotograma y omitidos. Una GPU ocupada es la que limita los FPS.",
        "DARNER_PANEL_MEMORY" => "La RAM que usa el juego y la memoria de vídeo que usa de la que le da Windows, más la compartida.",
        "DARNER_PANEL_CPU" => "Lo ocupada que está la CPU, por el juego y en todo el equipo, y la RAM libre.",
        "DARNER_PANEL_SPECS" => "La CPU y su frecuencia, la RAM y su velocidad, la GPU y su memoria de vídeo.",
        "DARNER_PANEL_GRAPHS" => "Muestra en el panel F3 gráficas de los dos últimos minutos: FPS, CPU, RAM y VRAM. Debajo, barras con el tiempo de envío de cada fotograma y lo que ocupa la VRAM.",
        "DARNER_PANEL_COST" => "Los microsegundos que tarda el propio panel cada fotograma. Para pruebas; apagado por defecto.",
        "DARNER_FULLSCREEN" => "Sí: el juego llena la pantalla en una ventana sin bordes. No: una ventana normal que puedes mover y redimensionar.",
        "DARNER_HDR" => "Sí: el juego dibuja en HDR para el brillo de tu pantalla. Activa antes el HDR de Windows. No: SDR, como siempre.",
        "DARNER_CONTROLS" => "Elige el dispositivo que usarás para jugar. Auto: indicaciones de mando, o de teclado con ratón y teclado activos. DualSense muestra los botones de PlayStation.",
        "DARNER_MOUSE_CAPTURE" => "Sí: el ratón se queda en la ventana del juego y el puntero se oculta mientras juegas. No: el puntero queda libre.",
        "DARNER_MNK" => "Sí: juega con teclado y ratón (las teclas están en Asignación de teclas) y el juego muestra indicaciones de teclado. No: solo mando.",
        BINDS => "Abre la lista de acciones y sus teclas para asignar otra tecla o botón del ratón. Necesita ratón con teclado activo.",
        "DARNER_VEHICLE_AUTO_CENTER" => "Sí: el juego vuelve a poner la cámara detrás del vehículo que conduces. No: la cámara se queda donde la giraste.",
        "DARNER_KEY_STICK_MENU" => "Cuánto empujan las teclas el stick en el mapa y los menús, para que WASD mueva la selección más despacio. 1 es la velocidad del juego; por defecto 0,5.",
        "DARNER_IME_ENGLISH" => "Sí: usa una distribución de teclado inglesa en la ventana del juego, para que el método de entrada de otro idioma no se quede con las teclas.",
        ADAPTER => "Qué tarjeta gráfica ejecuta el juego en un equipo con más de una. Auto deja que elijan Windows y el juego.",
        "DARNER_DLSS_PRESET" => "El modelo de DLSS que escala. Predeterminado: el que trae el juego. Auto: el que aconseja NVIDIA para cada modo. O elige uno.",
        SHARPEN => "Aumenta la nitidez de la imagen de DLSS antes de dibujar la interfaz. Más alto, más nítido. Solo con DLSS. Se aplica al momento.",
        SHARPENER => "NIS sigue los bordes; CAS afila también las texturas finas. CAS solo funciona con color de 8 bits; si no, NIS. Se aplica al momento.",
        "DARNER_AMBIENT" => "Luz para los sitios que el juego ilumina con su trazado de rayos, hecha sin él. Más alto, más claro en la sombra. Desactivada: interiores y sombras más oscuros.",
        "DARNER_SHADOW_LIFT" => "Aclara las zonas de sombra. Ajusta la intensidad entre el 0 % y el 100 %. Se aplica al momento.",
        "DARNER_PROBE_NEUTRAL" => "Luz gris neutra donde la estimación de luz no tiene, en lugar de un tono de color. Sin efecto con trazado de rayos o sin estimación de luz.",
        "DARNER_AMBIENT_SPECULAR" => "Los reflejos reciben un sustituto de lo que mostrarían en lugar del cielo. Puede dar colores raros: desactívalo si los reflejos se ven mal.",
        "DARNER_AMBIENT_AIR" => "La luz máxima de la niebla y la bruma. Más bajo evita que la niebla brille demasiado. Sin límite: como la hace el juego.",
        RT => "Luz, sombras y reflejos del juego. Software: en los núcleos de trazado de rayos si la tarjeta los tiene, si no en shaders. Hardware: siempre en los núcleos. Desactivado: la estimación de luz los sustituye.",
        ASPECT => "La forma de la imagen (Series X a 1440 líneas; no a 3840 × 2160). Elige la forma de tu monitor para llenarlo; otra forma se muestra con bandas negras. 16:9 es 2560 × 1440.",
        "DARNER_EXPOSURE" => "Aclara u oscurece toda la imagen en pasos de EV. 0: la imagen tal cual. Se aplica al momento.",
        "DARNER_NO_VIGNETTE" => "No: se quita la viñeta de la imagen. Los shaders se traducen otra vez, una sola vez.",
        "DARNER_NO_AIM_VIGNETTE" => "No: sin viñeta al apuntar o al ir rápido; también la exposición. Necesita el ejecutable 1.0.2.1 del juego.",
        "DARNER_NO_SCREEN_GRADIENT" => "No: arriba, abajo y los lados no se oscurecen. Los shaders se traducen otra vez, una sola vez.",
        "DARNER_NO_SCREEN_OVERLAY" => "No: sin textura a pantalla completa sobre la imagen. Prueba contra una banda oscura arriba.",
        "DARNER_NO_DOF" => "No: no se desenfoca lo que está más cerca o más lejos del foco.",
        "DARNER_NO_LENS_FLARE" => "No: sin destellos de lente. Necesita el ejecutable 1.0.2.1 del juego.",
        "DARNER_WATER_LIGHT" => "Sí: el agua recibe la luz de su propia profundidad. No: el agua es más oscura y azul, algo más rápido.",
        "DARNER_LEAVE_OUT" => "Omitir: se saltan dos pasos del juego, la reubicación de caras y la calima de calor. Más rápido; rompían la imagen en algunas tarjetas. Ejecutar: el juego hace los dos.",
        "DARNER_EARLY_DEPTH" => "Descarta los píxeles tapados antes de colorearlos, como en consola. Más rápido. Desactivarlo es para pruebas.",
        "DARNER_WC_NO_BACK" => "Lo que escriben los shaders en buffers grandes se queda en la tarjeta, sin copiarse al equipo cada fotograma. Más rápido. Desactívalo solo para probar una parte que falta.",
        "DARNER_INPLACE_VIEW" => "La tarjeta lee partes de la memoria del juego donde están, sin copia. Menos memoria del equipo; puede ser más lento o no funcionar en todas las tarjetas.",
        "DARNER_VRAM_BUDGET_MB" => "La memoria de vídeo máxima que intenta usar el juego. Menos deja sitio a otras aplicaciones, pero las texturas pueden cargar más tarde. Auto: lo que Windows dice que tiene la tarjeta.",
        "DARNER_SOFT_VIEWS" => "La memoria que el juego asigna dos veces se guarda como copias y no como vistas de Windows, que congelaban el juego en los cortes.",
        "DARNER_TEXTURE_NO_WAIT" => "Una textura que aún carga se muestra con lo que hay, sin esperarla. Menos parones; una textura borrosa un momento.",
        "DARNER_TEXTURE_QUALITY" => "Menos memoria de vídeo, más borroso de cerca. Alta: texturas de 2048 o más a la mitad. Media: de 1024 o más. La mitad: todas de 256 o más. Baja: la mínima. Requiere reiniciar.",
        "DARNER_PAINTED_EVERY" => "Cada cuánto se revisan las texturas que el juego repinta sin avisar. Más a menudo muestra los cambios antes, pero cuesta tiempo.",
        "DARNER_RELAY" => "Envía el dibujo del juego a la tarjeta desde un hilo propio. Etapas más altas son más rápidas y pueden mostrar triángulos rotos en algunos equipos: bájala si ocurre.",
        "DARNER_CARD_STEPS" => "Pasos que esperaban a la tarjeta en la CPU se hacen en la tarjeta en orden. Etapas más altas son más rápidas: bájala si la imagen se rompe.",
        "DARNER_PLACED_FILLS" => "Un relleno que lee lo que acaba de escribir una copia lo toma de la tarjeta, sin esperar. Más rápido en algunos equipos.",
        "DARNER_NARROW_BARRIERS" => "Las esperas entre trabajos de la GPU cubren solo lo que se usa. Puede ser más rápido. Es una prueba: desactívala si la imagen se rompe.",
        "DARNER_INDIRECT_BATCH" => "Los dibujados que calcula la tarjeta se envían en lotes. Etapas más altas agrupan más: más rápido. Bájala si faltan partes de la imagen.",
        "DARNER_CARD_BUFFERS_MIN_KB" => "El buffer más pequeño del juego que se compara en la tarjeta en lugar de en la CPU. 64 compara más allí: menos CPU, más memoria de vídeo.",
        "DARNER_PORT_CONSTANTS" => "El pequeño heap gráfico del juego se usa en su sitio cuando se puede. Activado por defecto salvo en RTX 30. Es una prueba: desactívalo si la imagen se rompe.",
        "DARNER_THIN" => "Las llamadas de dibujo del juego se graban en hilos propios. Suele ser más rápido. La generación de fotogramas lo necesita, o Async submit.",
        "DARNER_JOIN_PARTS" => "Cuántas partes del trabajo del juego se envían juntas a la tarjeta. 8 envía menos piezas y más grandes: menos tiempo de CPU.",
        "DARNER_ASYNC_SUBMIT" => "El trabajo para la tarjeta se envía en orden desde un hilo propio. Permite la generación de fotogramas con Listas finas desactivado.",
        HOME_ROW => "Dónde se guardan ajustes, partidas, registros y descargas. Predeterminada: %LOCALAPPDATA%\\darner en C:. El próximo arranque los copia allí y mueve la caché de shaders. DARNER_HOME en Windows tiene prioridad.",
        CACHE_ROW => "Dónde se guardan los shaders traducidos y los pipelines (varios GB). Predeterminada: la de darner.toml, o cache en la carpeta de Darner. El próximo arranque mueve la caché allí. DARNER_CACHE_DIR en Windows tiene prioridad.",
        REFLEX => "Reduce el retraso de los controles: ajusta el envío de trabajo de la CPU a la GPU y evita encolar fotogramas de más. Ayuda cuando limita la GPU, con trazado de rayos y con generación de fotogramas. Boost mantiene alto el reloj de la GPU.",
        "DARNER_SKIP_BINK" => "Salta los logotipos y vídeos de introducción al arrancar. Los vídeos durante la partida se siguen viendo.",
        STYLE => "Cómo se ve este menú: el aspecto nuevo (pestañas y ayuda al lado) o la caja clásica. Se aplica al momento.",
        TEXT => "El tamaño del texto e indicadores de botones de este menú. Valor predeterminado: pequeño.",
        SEE => "Cuánto del juego se ve a través del fondo de este menú. Valor predeterminado: 20 %.",
        _ => "",
    }
}

/// What a setting does, in English.
fn help_en(var: &str) -> String {
    match var {
        MIP_BIAS => "Adds to the game's texture LOD bias. Negative is sharper and may shimmer. Auto: NVIDIA's advice for DLSS; soft: one step less. Partly at once, fully at the next start.".to_owned(),
        LANGUAGE => "Darner's language: English, Spanish or Chinese. This menu changes at once; the other texts after saving and restarting (in Spanish they stay in English).".to_owned(),
        PRELOAD_JOBS => "How many threads the shader preload uses, to leave the rest of the PC free. Auto: every core to translate, two thirds to make.".to_owned(),
        STYLE => "How this menu looks: the new look (tabs, help on the side) or the classic box. Applies at once.".to_owned(),
        TEXT => "The size of this menu's text and button prompts. Default: small.".to_owned(),
        SEE => "How much of the game shows through this menu's background. Default: 20%.".to_owned(),
        "DARNER_MENU_FPS" => "Sets the maximum frame rate. Lowering it applies at once; raising it above the rate the game started with, at the next start.".to_owned(),
        "DARNER_PANEL_GRAPHS" => "Shows graphs of the last two minutes in the F3 panel: FPS, CPU, RAM and VRAM. Below them, bars with the time to send each frame and what fills the VRAM.".to_owned(),
        _ => sentence(&about_item(var).iter().filter(|l| !l.is_empty()).map(|l| menu_words(l)).collect::<Vec<_>>().join(" ")),
    }
}

/// The menu's capitals as a sentence: lower case, with a capital at each sentence's start and the
/// names and abbreviations that keep theirs.
fn sentence(caps: &str) -> String {
    const KEEP: [&str; 34] = [
        "FPS", "GPU", "VRAM", "RAM", "HUD", "DLSS", "NIS", "CAS", "FSR", "RTX", "HDR", "SDR", "MFG", "CPU", "PC", "PCS", "GB", "MB", "KB",
        "DLAA", "AMD", "NVIDIA", "WASD", "PS", "F1", "F2", "F3", "DARNER_HOME", "DARNER_CACHE_DIR", "SUBMIT", "SMPTE", "PQ", "ID", "OK",
    ];
    let mut out = String::with_capacity(caps.len());
    let mut start = true;
    let mut word = String::new();
    let mut last = String::new();
    let flush = |word: &mut String, out: &mut String, start: &mut bool, last: &mut String| {
        if word.is_empty() {
            return;
        }
        let upper = word.to_ascii_uppercase();
        let shown = if KEEP.contains(&upper.as_str()) || upper.chars().any(|c| c.is_ascii_digit()) && upper.ends_with('X') && upper.len() <= 3 {
            if upper.len() <= 3 && upper.ends_with('X') && upper[..upper.len() - 1].chars().all(|c| c.is_ascii_digit()) {
                format!("{}×", &upper[..upper.len() - 1])
            } else if upper == "PCS" {
                "PCs".to_owned()
            } else {
                upper.clone()
            }
        } else if (upper == "X" || upper == "S") && last == "SERIES" {
            upper.clone()
        } else {
            match upper.as_str() {
                "WINDOWS" => "Windows".to_owned(),
                "GITHUB" => "GitHub".to_owned(),
                "DARNER" => "Darner".to_owned(),
                "SERIES" => "Series".to_owned(),
                "DUALSENSE" => "DualSense".to_owned(),
                "PLAYSTATION" => "PlayStation".to_owned(),
                _ => {
                    let lower = word.to_lowercase();
                    if *start {
                        let mut c = lower.chars();
                        c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
                    } else {
                        lower
                    }
                }
            }
        };
        out.push_str(&shown);
        *last = upper;
        *start = false;
        word.clear();
    };
    let chars: Vec<char> = caps.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        // A dot or a dash inside a word (a file's name) is part of it.
        let inside = matches!(ch, '.' | '-') && !word.is_empty() && chars.get(i + 1).is_some_and(|n| n.is_alphanumeric());
        if ch.is_alphanumeric() || ch == '_' || ch == '\'' || inside {
            word.push(ch);
        } else {
            flush(&mut word, &mut out, &mut start, &mut last);
            out.push(ch);
            if matches!(ch, '.' | '!' | '?') {
                start = true;
            }
        }
    }
    flush(&mut word, &mut out, &mut start, &mut last);
    out
}

/// A value as the new look shows it: the menu's capitals in words (sizes with ×, an arrow for
/// "TO", a comma for a decimal point in Spanish).
fn value_text(var: &str, caps: &str, es: bool) -> String {
    // The menu's values are message keys (`locales/*.json`) since its words were translated.
    let caps = menu_words(caps);
    let pair: Option<(&str, &str)> = match (var, caps) {
        (PRESET, "CUSTOM") => Some(("Custom", "Personalizado")),
        (PRESET, "ULTRA PERFORMANCE") => Some(("Ultra performance", "Máximo rendimiento")),
        (PRESET, "LOW") => Some(("Low", "Bajo")),
        (PRESET, "MEDIUM") => Some(("Medium", "Medio")),
        (PRESET, "HIGH") => Some(("High", "Alto")),
        (PRESET, "VERY HIGH") => Some(("Very high", "Muy alto")),
        (PRESET, "MAX (HIGHEST QUALITY)") => Some(("Max (best picture)", "Máximo (mejor imagen)")),
        (DLSS, "QUALITY") => Some(("Quality", "Quality")),
        (DLSS, "BALANCED") => Some(("Balanced", "Balanced")),
        (DLSS, "PERFORMANCE") => Some(("Performance", "Performance")),
        (DLSS, "ULTRA PERFORMANCE") => Some(("Ultra Performance", "Ultra Performance")),
        (DLSS, "DLAA (NATIVE)") => Some(("DLAA (native)", "DLAA (nativo)")),
        ("DARNER_MENU_FPS", "NONE") => Some(("No limit", "Sin límite")),
        ("DARNER_MENU_FPS", "30 (THE GAME)") => Some(("30 FPS", "30 FPS")),
        ("DARNER_MENU_FPS", "60") => Some(("60 FPS", "60 FPS")),
        ("DARNER_MENU_FPS", "120") => Some(("120 FPS", "120 FPS")),
        ("DARNER_AMBIENT_AIR", "NONE") => Some(("No cap", "Sin límite")),
        (SHARPEN, "OFF") => Some(("Off", "Desactivada")),
        (LANGUAGE, "SYSTEM LANGUAGE") => Some(("System language", "Idioma del sistema")),
        (STYLE, "NEW LOOK") => Some(("New look", "Aspecto nuevo")),
        (STYLE, "CLASSIC") => Some(("Classic", "Clásico")),
        (TEXT, "SMALL (DEFAULT)") => Some(("Small", "Pequeño")),
        (TEXT, "MEDIUM") => Some(("Medium", "Medio")),
        (TEXT, "LARGE") => Some(("Large", "Grande")),
        (TEXT, "VERY LARGE") => Some(("Very large", "Muy grande")),
        (SEE, _) | ("DARNER_PANEL_SEE", _) if caps.starts_with("0%") => Some(("0% (solid)", "0 % (sólido)")),
        (_, "OFF (SOLID)") => Some(("0% (solid)", "0 % (sólido)")),
        (_, "OFF") => Some(("Off", "Desactivado")),
        (_, "ON") => Some(("On", "Activado")),
        (_, "NOT SET") => Some(("Not set", "Sin definir")),
        (_, "AUTO") => Some(("Auto", "Auto")),
        (_, "DEFAULT") => Some(("Default", "Predeterminado")),
        (_, "AUTO (BY MODE)") => Some(("Auto (by mode)", "Auto (según el modo)")),
        (_, "SERIES X") => Some(("Series X", "Series X")),
        (_, "SERIES S (FASTER)") => Some(("Series S (faster)", "Series S (mayor rendimiento)")),
        (_, "1280X720 (THE GAME)") => Some(("1280 × 720 (the game's)", "1280 × 720 (la del juego)")),
        (_, "1920X1080 (THE GAME)") => Some(("1920 × 1080 (the game's)", "1920 × 1080 (la del juego)")),
        (_, "640X360 (ARMS FLICKER)") => Some(("640 × 360 (arms flicker)", "640 × 360 (parpadean los brazos)")),
        (_, "1920X1080 TO 2560X1440") => Some(("1920 × 1080 → 2560 × 1440", "1920 × 1080 → 2560 × 1440")),
        (_, "30 (THE GAME)") => Some(("30 (the game's)", "30 (el del juego)")),
        (_, "SOFTWARE") => Some(("Software", "Software")),
        (_, "HARDWARE") => Some(("Hardware", "Hardware")),
        (_, "LEFT OUT") => Some(("Left out", "Omitir")),
        (_, "RUN (SLOWER, SMEARS)") => Some(("Run (slower, smears)", "Ejecutar (más lento, manchas)")),
        (_, "EVERY FRAME") => Some(("Every frame", "Cada fotograma")),
        (_, "EVERY 4 FRAMES") => Some(("Every 4 frames", "Cada 4 fotogramas")),
        (_, "FULL") => Some(("Full", "Completa")),
        (_, "HIGH (LESS VIDEO MEMORY)") => Some(("High (less video memory)", "Alta (menos memoria de vídeo)")),
        (_, "MEDIUM (LESS VIDEO MEMORY)") => Some(("Medium (less video memory)", "Media (menos memoria de vídeo)")),
        (_, "HALF (LESS STILL)") => Some(("Half (less still)", "La mitad (aún menos)")),
        (_, "LOW (QUARTER SIZE, LEAST)") => Some(("Low (quarter size, least)", "Baja (un cuarto, la mínima)")),
        (_, "6X (MOST)") => Some(("×6 (most)", "×6 (máximo)")),
        (_, "FSR 3 (OLDER CARDS)") => Some(("FSR 3 (older cards)", "FSR 3 (tarjetas antiguas)")),
        (_, "FSR 4 (EXPERIMENTAL)") => Some(("FSR 4 (experimental)", "FSR 4 (experimental)")),
        (_, "TOP LEFT") => Some(("Top left", "Superior izquierda")),
        (_, "TOP RIGHT") => Some(("Top right", "Superior derecha")),
        (_, "KEYBOARD") => Some(("Keyboard", "Teclado")),
        (_, "GAMEPAD") => Some(("Gamepad", "Mando")),
        (_, "DUALSENSE (NATIVE)") => Some(("DualSense (native)", "DualSense (nativo)")),
        (_, "0.5 (DEFAULT)") => Some(("0.5 (default)", "0,5 (predeterminado)")),
        (_, "1 (FULL)") => Some(("1 (full)", "1 (máximo)")),
        (_, "OFF (COPIES)") => Some(("Off (copies)", "Desactivado (copias)")),
        (_, "PART") => Some(("Part", "Parcial")),
        (_, "PART AND BUFFERS") => Some(("Part and buffers", "Parcial y buffers")),
        (_, "0 OFF") => Some(("0 (off)", "0 (desactivado)")),
        (_, "1 (OFF)") => Some(("1 (off)", "1 (desactivado)")),
        (_, "0% (OFF)") => Some(("0%", "0 %")),
        (_, "100% (MAX)") => Some(("100%", "100 %")),
        (_, "2.0 (MAX)") => Some(("2.0 (max)", "2,0 (máximo)")),
        (_, "DEFAULT (APPDATA ON C:)") => Some(("Default", "Predeterminada")),
        (_, "IN THE DARNER FOLDER") => Some(("In the Darner folder", "En la carpeta de Darner")),
        (_, "DEFAULT CACHE FOLDER") => Some(("Default", "Predeterminada")),
        (_, "ENGLISH") => Some(("English", "English")),
        (_, "ESPANOL") => Some(("Español", "Español")),
        (_, "20% (DEFAULT)") => Some(("20%", "20 %")),
        _ => None,
    };
    if let Some((en, sp)) = pair {
        return (if es { sp } else { en }).to_owned();
    }
    // Sizes, multipliers, decimals and free space.
    let mut s = caps.replace(" GB FREE", if es { " GB libres" } else { " GB free" });
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        let before = i.checked_sub(1).and_then(|j| chars.get(j)).is_some_and(|p| p.is_ascii_digit());
        let after = chars.get(i + 1).is_some_and(|n| n.is_ascii_digit());
        match c {
            'X' if before && after => out.push_str(" × "),
            'X' if before && chars.get(i + 1).is_none_or(|n| *n == ' ') && chars[..i].iter().all(|p| p.is_ascii_digit()) => {
                // "2X" before its number: "×2".
                out.insert(0, '×');
            }
            '.' if es && before && after => out.push(','),
            '%' if es && before => out.push_str(" %"),
            _ => out.push(c),
        }
    }
    s = out;
    s
}

/// A row's kind of control, from its values.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Control {
    /// Yes or no: whether it is on.
    Switch(bool),
    /// A slider: where along it (0 to 1).
    Slider(f32),
    /// Left and right through its values.
    Choice,
    /// Enter opens it or runs it.
    Open,
}

fn control(item: &Item, value: &str) -> Control {
    if item.var == BINDS {
        return Control::Open;
    }
    let values = item.values();
    if matches!(item.var, SHARPEN | "DARNER_SHADOW_LIFT" | "DARNER_KEY_STICK_MENU") && values.len() > 1 {
        let at = index_of(item, value).unwrap_or(0) as f32;
        return Control::Slider(at / (values.len() - 1) as f32);
    }
    let switch = |shown: &str| matches!(shown, "ON" | "OFF" | "SHOWN" | "HIDDEN" | "menu.value.on" | "menu.value.off" | "menu.value.shown" | "menu.value.hidden");
    if values.len() == 2 && values.iter().all(|(_, shown)| switch(shown)) {
        let on = index_of(item, value).is_some_and(|i| matches!(values[i].1, "ON" | "SHOWN" | "menu.value.on" | "menu.value.shown"));
        return Control::Switch(on);
    }
    Control::Choice
}

// ---------------------------------------------------------------------------------------------
// The menu's side.

impl Menu {
    /// Notes the language picked for the words read from the message keys ([`menu_words`]).
    fn look_language(&self) {
        let zh = match self.value(LANGUAGE) {
            "zh-CN" => true,
            "" | "auto" => darner_core::i18n::chinese(),
            _ => false,
        };
        CHINESE.store(zh, Ordering::Relaxed);
    }

    fn es(&self) -> bool {
        match self.value(LANGUAGE) {
            "es" => true,
            // The system's: Spanish if Windows is in Spanish (there is no catalog to find it by).
            "" | "auto" => darner_core::i18n::system_language().is_some_and(|tag| tag.to_ascii_lowercase().starts_with("es")),
            _ => false,
        }
    }

    /// The rows of tab `tab` in order: each item and action of it, but the picture row of the
    /// console not picked.
    pub(super) fn look_rows(&self, tab: usize) -> Vec<usize> {
        let series_s = self.value(CONSOLE) == "series-s";
        TABS[tab]
            .sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .filter(|e| match e {
                Entry::Var(v) => !(if series_s { *v == X_RES } else { *v == S_RES || *v == S_OUT }),
                Entry::Action(_) => true,
            })
            .filter_map(|e| row_of(*e))
            .collect()
    }

    /// The tab shown.
    pub(super) fn look_tab(&self) -> Option<usize> {
        self.look.as_ref().map(|g| g.tab)
    }

    /// For the in-game self test (`menu/selftest.rs`): where the arrow of `row` is drawn, the
    /// left one (`forward` false) or the right one, as the last picture laid it out. The right
    /// arrow is at the list's fixed place; the left one as far left of the split as it is right.
    pub(super) fn look_click_at(&self, row: usize, forward: bool) -> Option<(u32, u32)> {
        let g = self.look.as_ref()?;
        let rect = |fwd: bool| g.hits.iter().find(|(_, h)| matches!(h, Hit::Row(r, f) if *r == row && *f == fwd)).map(|(r, _)| r);
        let whole = rect(true)?;
        // The row's rect spans 72 to 1105 of the 1920-wide reference; the right arrow sits at 1068.
        let scale = (whole.x1 - whole.x0) / (1105.0 - 72.0);
        let right = whole.x0 + (1068.0 - 72.0) * scale - 6.0 * scale;
        let y = ((whole.y0 + whole.y1) / 2.0) as u32;
        if forward {
            return Some((right as u32, y));
        }
        let split = rect(false)?.x1;
        Some(((2.0 * split - right).max(0.0) as u32, y))
    }

    /// For the self test: the state of the drawing, in one line.
    pub(super) fn look_status(&self) -> String {
        let Some(g) = self.look.as_ref() else { return "classic box (new look off)".to_owned() };
        let buffers = g.buffers.as_ref().map_or("none".to_owned(), |b| format!("{}x{} written={}", b.width, b.height, b.written));
        format!("tab={} hits={} misses={} failed_at={:?} buffers={buffers} scroll={:.0}", g.tab, g.hits.len(), g.misses, g.failed_at.map(|f| f.1), g.scroll[g.tab])
    }

    /// The menu opened: the row picked is one of the tab shown.
    pub(super) fn look_opened(&mut self) {
        let Some(tab) = self.look_tab() else { return };
        let rows = self.look_rows(tab);
        if !rows.contains(&self.at) {
            self.at = rows.first().copied().unwrap_or(0);
        }
        if let Some(g) = self.look.as_mut() {
            g.confirm = None;
        }
    }

    /// Each frame: F / Y held fills the ring; full, it asks to reset the tab.
    pub(super) fn look_tick(&mut self) {
        let held = super::reset_held() && !self.picking && self.binds.is_none();
        let Some(g) = self.look.as_mut() else { return };
        if !held {
            if g.hold.take().is_some() {
                self.changed = true;
            }
            g.hold_done = false;
            return;
        }
        if g.hold_done || g.ask_reset || g.confirm.is_some() {
            return;
        }
        let since = *g.hold.get_or_insert_with(std::time::Instant::now);
        if since.elapsed() >= HOLD_RESET {
            g.hold = None;
            g.hold_done = true;
            g.ask_reset = true;
        }
        self.changed = true;
    }

    /// How full the reset ring is, 0 to 1.
    fn hold_fill(g: &State) -> f32 {
        g.hold.map_or(0.0, |s| (s.elapsed().as_secs_f32() / HOLD_RESET.as_secs_f32()).min(1.0))
    }

    /// Turns to the tab `step` away, the row picked there as it was left.
    fn look_turn(&mut self, step: isize) {
        let Some(g) = self.look.as_mut() else { return };
        g.picked[g.tab] = Some(self.at);
        g.tab = (g.tab as isize + step).rem_euclid(TABS.len() as isize) as usize;
        let tab = g.tab;
        let remembered = g.picked[tab];
        let rows = self.look_rows(tab);
        self.at = remembered.filter(|r| rows.contains(r)).or_else(|| rows.first().copied()).unwrap_or(0);
        self.preset_pick = None;
        self.note.clear();
        self.changed = true;
    }

    fn look_tab_to(&mut self, tab: usize) {
        if let Some(now) = self.look_tab() {
            self.look_turn(tab as isize - now as isize);
        }
    }

    /// A key while the new look is shown, before the menu's own handling: the tabs, the
    /// confirmation, and the actions that ask first. Whether it was taken.
    pub(super) fn look_key(&mut self, vk: u16, pad: bool) -> bool {
        let Some(g) = self.look.as_mut() else { return false };
        if vk != VK_LBUTTON && vk != VK_RBUTTON {
            g.pad = pad;
        }
        if g.ask_reset {
            match vk {
                VK_RETURN => {
                    g.ask_reset = false;
                    let tab = g.tab;
                    let rows = self.look_rows(tab);
                    self.reset_rows(&rows);
                }
                VK_ESCAPE | VK_RBUTTON => g.ask_reset = false,
                _ => {}
            }
            self.changed = true;
            return true;
        }
        if let Some((action, on)) = g.confirm {
            match vk {
                VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => g.confirm = Some((action, !on)),
                VK_RETURN => {
                    g.confirm = None;
                    if on {
                        self.activate_action(action, true);
                    }
                }
                VK_ESCAPE | VK_RBUTTON => g.confirm = None,
                VK_LBUTTON => {
                    let hit = self.cursor().and_then(|pos| self.look_hit(pos));
                    let Some(g) = self.look.as_mut() else { return true };
                    match hit {
                        Some(Hit::Confirm) => {
                            g.confirm = None;
                            self.activate_action(action, true);
                        }
                        Some(Hit::Cancel) => g.confirm = None,
                        _ => {}
                    }
                }
                _ => {}
            }
            self.changed = true;
            return true;
        }
        // In the key bindings or the list of saves: the menu's own handling.
        // Q / E and LB / RB there too leave it for the tab before or after (not while a
        // binding waits for its key: Q or E may be the key).
        let waiting = self.binds.as_ref().is_some_and(|b| b.waiting.is_some());
        if (self.picking || self.binds.is_some()) && !waiting && matches!(vk, VK_Q | 0x21 | VK_E | 0x22) {
            self.picking = false;
            self.binds = None;
            self.look_turn(if matches!(vk, VK_Q | 0x21) { -1 } else { 1 });
            return true;
        }
        if self.picking || self.binds.is_some() {
            return false;
        }
        // SAFETY: a plain query.
        let ctrl = unsafe { GetAsyncKeyState(i32::from(VK_CONTROL)) } < 0;
        match vk {
            // Q / E on the keyboard; LB / RB come from the pad as Page Up / Page Down (menu_pad.rs).
            // Space / X: the picked setting back to its default. F / Y is read held (look_tick).
            super::VK_SPACE => {
                if self.at < ITEMS.len() {
                    self.reset_rows(&[self.at]);
                }
            }
            super::VK_F => {}
            VK_Q | 0x21 => self.look_turn(-1),
            VK_E | 0x22 => self.look_turn(1),
            // A switch flips at the first press, also from a value not set yet.
            VK_LEFT | VK_RIGHT | VK_RETURN if !ctrl && self.look_switch(self.at) => {}
            VK_LEFT if ctrl => self.look_turn(-1),
            VK_RIGHT if ctrl => self.look_turn(1),
            VK_RETURN if self.at >= ITEMS.len() && ASKED.contains(&(self.at - ITEMS.len())) => {
                let at = self.at - ITEMS.len();
                if let Some(g) = self.look.as_mut() {
                    g.confirm = Some((at, false));
                }
                self.changed = true;
            }
            VK_LBUTTON => {
                let hit = self.cursor().and_then(|pos| self.look_hit(pos));
                match hit {
                    Some(Hit::Tab(tab)) => self.look_tab_to(tab),
                    Some(Hit::Row(row, _)) if row >= ITEMS.len() && ASKED.contains(&(row - ITEMS.len())) => {
                        self.at = row;
                        if let Some(g) = self.look.as_mut() {
                            g.confirm = Some((row - ITEMS.len(), false));
                        }
                        self.changed = true;
                    }
                    Some(Hit::Row(row, _)) if self.look_switch(row) => self.at = row,
                    // A row: the menu's own click, stepping by the side clicked.
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }

    /// Row `row` flipped when it is drawn as a switch: to the other of the two values it shows.
    /// A step from a value not set (or the launcher's own) went to the first in the list,
    /// which can be the one shown already: a click that did nothing (03-12).
    fn look_switch(&mut self, row: usize) -> bool {
        let Some(item) = ITEMS.get(row) else { return false };
        let Control::Switch(on) = control(item, &self.values[row]) else { return false };
        let values = item.values();
        let Some(to) = values.iter().position(|(_, shown)| matches!(*shown, "ON" | "SHOWN" | "menu.value.on" | "menu.value.shown") != on) else { return false };
        // From the other listed value, one step reaches it whatever else is in the cycle.
        self.values[row] = values[1 - to].0.to_owned();
        self.change_and_save(row, if to == 1 { 1 } else { -1 });
        self.changed = true;
        true
    }

    /// What is at `pos` of the picture, as the last drawing laid it out.
    fn look_hit(&self, pos: (u32, u32)) -> Option<Hit> {
        let g = self.look.as_ref()?;
        // The confirmation covers the rest.
        let hits = g.hits.iter().filter(|(_, h)| g.confirm.is_none() || matches!(h, Hit::Cancel | Hit::Confirm));
        hits.into_iter().find(|(r, _)| r.holds(pos)).map(|(_, h)| *h)
    }

    /// The row under the mouse, as the menu's hover and clicks take it: `x` 0 steps back, the
    /// most steps forward (`setting_step`).
    pub(super) fn look_box_hit(&self, pos: (u32, u32)) -> Option<BoxHit> {
        match self.look_hit(pos)? {
            Hit::Row(row, forward) => Some(BoxHit { row, step: if forward { 1 } else { -1 }, tab: None, tab_hit: None }),
            _ => None,
        }
    }

    /// Records the menu over `back` (in the copy-destination state, left so): drawn again only
    /// when something changed. False when this picture cannot take it (the classic box then).
    pub(super) fn look_draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT) -> bool {
        if !super::super::overlay::takes(format) || width < 64 || height < 64 {
            return false;
        }
        let Some(g) = self.look.as_mut() else { return false };
        if g.failed_at == Some((format, (width, height))) {
            return false;
        }
        #[cfg(any(feature = "diagnostics", feature = "record"))]
        let _ours = crate::replay::record::unrecorded();
        if g.buffers.as_ref().is_none_or(|b| (b.width, b.height) != (width, height)) {
            // The old ones go: every list that read them keeps them alive until the card is
            // done with it (`HostList::keep` below), the D3D12 way of waiting on its fence.
            drop(g.buffers.take());
            g.buffers = Buffers::new(host, width, height);
            if g.buffers.is_none() {
                g.failed_at = Some((format, (width, height)));
                return false;
            }
            self.changed = true;
        }
        if std::mem::take(&mut self.changed) {
            let mut background = self.look.as_mut().and_then(|g| g.background.take());
            let scroll = self.look.as_ref().map_or(0.0, |g| g.scroll[g.tab]);
            let drawn = render(self, (width, height), scroll, &mut background);
            let Some(g) = self.look.as_mut() else { return false };
            g.background = background;
            match drawn {
                // Only a picture that reached its upload is the one on screen: its clicks and scroll
                // are taken then, and only then the misses forgotten.
                Some((canvas, hits, scroll)) if g.buffers.as_mut().is_some_and(|b| b.write(host, &canvas)) => {
                    g.hits = hits;
                    g.scroll[g.tab] = scroll;
                    g.misses = 0;
                }
                _ => {
                    // Not drawn (no canvas, or no upload memory): the last picture and its clicks
                    // stay; tried again next frame; after a few in a row, the classic box.
                    g.misses += 1;
                    if g.misses >= MOST_MISSES {
                        g.failed_at = Some((format, (width, height)));
                        return false;
                    }
                    self.changed = true;
                }
            }
        }
        let Some(g) = self.look.as_mut() else { return false };
        let Some(b) = g.buffers.as_mut() else { return false };
        if !b.written {
            return true;
        }
        // SAFETY: an open list and live buffers.
        unsafe {
            if std::mem::take(&mut b.fresh) {
                // Let go once the copy is recorded: the list holds it until the card is done, and
                // what stays on screen is in `card`.
                if let Some((upload, _)) = b.upload.take() {
                    list.list.CopyResource(&b.card, &upload);
                    list.keep(&upload);
                }
                crate::barstat::rb(&list.list, &[transition(&b.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)]);
            }
        }
        list.keep(&b.card);
        super::super::overlay::draw(host, list, back, format, (width, height), &b.card, b.pitch, (0, 0), (width, height), -1.0)
    }
}

/// Frames the menu may fail to paint in a row before the classic box takes over.
const MOST_MISSES: u8 = 3;

/// The picture's buffers: the upload the last painting was written into, and the card's copy
/// the blend reads.
///
/// Each painting goes into an upload of its own, never one written before: the presenter may
/// have any number of frames in the air (it makes another list when none has finished), so a
/// ring of a few could be written while the card still copies from it. The one let go stays
/// alive in each list that copied it (`HostList::keep`) until the card is done with that list.
struct Buffers {
    width: u32,
    height: u32,
    pitch: u32,
    upload: Option<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    /// The upload made with the buffers is still unwritten.
    unused: bool,
    fresh: bool,
    written: bool,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}


impl Buffers {
    fn new(host: &Host, width: u32, height: u32) -> Option<Buffers> {
        let pitch = (width * 4).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        // Its first upload now, so a PC short of memory falls back to the classic box at once.
        let upload = Some(host.upload_buffer_own(bytes)?);
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card).ok()?;
        }
        let card = card?;
        crate::cardledger::made(&host.device, &card, crate::cardledger::Kind::OtherLocal);
        Some(Buffers { width, height, pitch, upload, card, fresh: false, written: false, unused: true })
    }

    /// Writes `canvas` into an upload the card has never read. False if none could be made.
    fn write(&mut self, host: &Host, canvas: &Canvas) -> bool {
        if (canvas.width, canvas.height) != (self.width, self.height) {
            // Nothing written: the last picture and its clicks stay.
            return false;
        }
        // The one made with the buffers, untouched yet; after it, a new one each time.
        if !std::mem::take(&mut self.unused) {
            let Some(upload) = host.upload_buffer_own(u64::from(self.pitch) * u64::from(self.height)) else { return false };
            self.upload = Some(upload);
        }
        let Some(to) = self.upload.as_ref().map(|u| u.1) else { return false };
        let (w, pitch) = (self.width as usize, self.pitch as usize);
        let from = canvas.bgra();
        for y in 0..self.height as usize {
            let src = &from[y * w * 4..(y + 1) * w * 4];
            // SAFETY: a mapped upload buffer of `pitch * height` bytes that no list has read yet.
            let dst = unsafe { std::slice::from_raw_parts_mut(to.add(y * pitch), w * 4) };
            pack_row(src, dst);
        }
        self.fresh = true;
        self.written = true;
        true
    }
}

/// A row of the canvas (blue, green, red, and our alpha, 0 where GDI drew text: solid) as
/// red, green, blue, alpha.
fn pack_row(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = if s[3] == 0 { 255 } else { s[3] };
    }
}

// ---------------------------------------------------------------------------------------------
// Drawing.

const PLUM_TL: Rgb = (0x5A, 0x2E, 0x63);
const PLUM_BL: Rgb = (0x45, 0x24, 0x56);
const PLUM_TR: Rgb = (0x92, 0x4D, 0x8A);
const PLUM_BR: Rgb = (0x5B, 0x25, 0x65);
const WHITE: Rgb = (0xFF, 0xFF, 0xFF);
const IVORY: Rgb = (0xFB, 0xF3, 0xED);
const LILAC: Rgb = (0xD5, 0xA2, 0xD4);
const INK: Rgb = (0x24, 0x00, 0x38);
const PINK: Rgb = (0xFD, 0x74, 0xAF);
const DARK: Rgb = (0x3A, 0x1D, 0x46);
const DIM: Rgb = (0xB8, 0x9C, 0xC0);

const TITLE_FACE: &str = "Bahnschrift SemiBold Condensed";
const HEAD_FACE: &str = "Bahnschrift SemiBold Condensed";
const BODY_FACE: &str = "Verdana";

/// The reference's measures scaled into the picture: `k` reference pixels to one, and the
/// 16:9 area's corner.
#[derive(Clone, Copy)]
struct Geo {
    k: f32,
    ox: f32,
    oy: f32,
    /// The text's own scale ([`TEXT`]): letters and button prompts, not the layout.
    text: f32,
}

impl Geo {
    fn of((w, h): (u32, u32)) -> Geo {
        let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
        Geo { k, ox: (w as f32 - 1920.0 * k) / 2.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: 1.0 }
    }
    fn x(&self, v: f32) -> f32 {
        self.ox + v * self.k
    }
    fn y(&self, v: f32) -> f32 {
        self.oy + v * self.k
    }
    fn s(&self, v: f32) -> f32 {
        v * self.k
    }
    fn px(&self, v: f32) -> u32 {
        (v * self.k * self.text).round().max(8.0) as u32
    }
    /// A button prompt's measure, grown with the text.
    fn key(&self, v: f32) -> f32 {
        v * self.k * self.text
    }
    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect { x0: self.x(x0), y0: self.y(y0), x1: self.x(x1), y1: self.y(y1) }
    }
}

/// The canvas's pixels to paint shapes on.
struct Paint<'a> {
    px: &'a mut [u8],
    w: i32,
    h: i32,
}

fn mix(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (mix(a.0, b.0, t), mix(a.1, b.1, t), mix(a.2, b.2, t))
}

impl Paint<'_> {
    fn of(c: &mut Canvas) -> Paint<'_> {
        let (w, h) = (c.width as i32, c.height as i32);
        Paint { px: c.bgra_mut(), w, h }
    }

    /// `rgb` over pixel `(x, y)` by `a`; `solid`: the pixel becomes as solid as that much of it.
    fn put(&mut self, x: i32, y: i32, (r, g, b): Rgb, a: f32, solid: bool) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let i = (y * self.w + x) as usize * 4;
        let p = &mut self.px[i..i + 4];
        p[0] = mix(p[0], b, a);
        p[1] = mix(p[1], g, a);
        p[2] = mix(p[2], r, a);
        if solid {
            let old = if p[3] == 0 { 255.0 } else { f32::from(p[3]) };
            p[3] = (old + (255.0 - old) * a).round().clamp(1.0, 255.0) as u8;
        }
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32, solid: bool) {
        let (ix0, iy0) = (x0.floor() as i32, y0.floor() as i32);
        let (ix1, iy1) = (x1.ceil() as i32, y1.ceil() as i32);
        for y in iy0.max(0)..iy1.min(self.h) {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            for x in ix0.max(0)..ix1.min(self.w) {
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                self.put(x, y, rgb, a * cx * cy, solid);
            }
        }
    }

    /// A rectangle from `left` on the left to `right` on the right, solid.
    fn gradient(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, left: Rgb, right: Rgb) {
        let span = (x1 - x0).max(1.0);
        for x in x0.floor() as i32..x1.ceil() as i32 {
            let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            let c = mix_rgb(left, right, t);
            for y in y0.floor() as i32..y1.ceil() as i32 {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                self.put(x, y, c, cx * cy, true);
            }
        }
    }

    /// Lines round a rectangle, `t` thick.
    fn outline(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, t: f32, rgb: Rgb, a: f32) {
        self.rect(x0, y0, x1, y0 + t, rgb, a, false);
        self.rect(x0, y1 - t, x1, y1, rgb, a, false);
        self.rect(x0, y0 + t, x0 + t, y1 - t, rgb, a, false);
        self.rect(x1 - t, y0 + t, x1, y1 - t, rgb, a, false);
    }

    /// A shape by its signed distance (negative inside) over its box, smoothed at the edge.
    fn shape(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), rgb: Rgb, a: f32, solid: bool, d: impl Fn(f32, f32) -> f32) {
        for y in (y0.floor() as i32 - 1).max(0)..(y1.ceil() as i32 + 1).min(self.h) {
            for x in (x0.floor() as i32 - 1).max(0)..(x1.ceil() as i32 + 1).min(self.w) {
                let cover = (0.5 - d(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.put(x, y, rgb, a * cover, solid);
                }
            }
        }
    }

    /// A pill `w` x `h` at `(x, y)`.
    fn capsule(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb, solid: bool) {
        let r = h / 2.0;
        let (ax, bx, cy) = (x + r, x + w - r, y + r);
        self.shape((x, y, x + w, y + h), rgb, 1.0, solid, |px, py| {
            let qx = px.clamp(ax, bx);
            ((px - qx).powi(2) + (py - cy).powi(2)).sqrt() - r
        });
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, rgb: Rgb, a: f32, solid: bool) {
        self.shape((cx - r, cy - r, cx + r, cy + r), rgb, a, solid, |px, py| ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, t: f32, rgb: Rgb) {
        self.shape((cx - r - t, cy - r - t, cx + r + t, cy + r + t), rgb, 1.0, true, |px, py| {
            (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r).abs() - t / 2.0
        });
    }

    /// A line from `a` to `b`, `t` thick, round at its ends.
    fn line(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), t: f32, rgb: Rgb, solid: bool) {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let r = t / 2.0;
        let b = (ax.min(bx) - r, ay.min(by) - r, ax.max(bx) + r, ay.max(by) + r);
        self.shape(b, rgb, 1.0, solid, |px, py| {
            let s = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            ((px - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r
        });
    }

    /// A chevron pointing left or right, its middle at `(x, y)`, `h` high.
    fn chevron(&mut self, x: f32, y: f32, h: f32, right: bool, rgb: Rgb) {
        let w = h * 0.45 * if right { 1.0 } else { -1.0 };
        let t = (h * 0.13).max(1.4);
        self.line((x - w / 2.0, y - h / 2.0), (x + w / 2.0, y), t, rgb, true);
        self.line((x + w / 2.0, y), (x - w / 2.0, y + h / 2.0), t, rgb, true);
    }

    /// A chevron pointing up or down, its middle at `(x, y)`, `w` wide.
    fn chevron_v(&mut self, x: f32, y: f32, w: f32, down: bool, rgb: Rgb) {
        let h = w * 0.45 * if down { 1.0 } else { -1.0 };
        let t = (w * 0.13).max(1.4);
        self.line((x - w / 2.0, y - h / 2.0), (x, y + h / 2.0), t, rgb, true);
        self.line((x, y + h / 2.0), (x + w / 2.0, y - h / 2.0), t, rgb, true);
    }

}

/// The background: the plum gradient (darkest bottom left, lightest top right), as see-through
/// as `alpha` (1 to 255) says.
fn background((w, h): (u32, u32), alpha: u8) -> Vec<u8> {
    let mut px = vec![0u8; w as usize * h as usize * 4];
    let (fw, fh) = ((w.max(2) - 1) as f32, (h.max(2) - 1) as f32);
    for y in 0..h as usize {
        let v = y as f32 / fh;
        let left = mix_rgb(PLUM_TL, PLUM_BL, v);
        let right = mix_rgb(PLUM_TR, PLUM_BR, v);
        for x in 0..w as usize {
            let c = mix_rgb(left, right, x as f32 / fw);
            let i = (y * w as usize + x) * 4;
            px[i..i + 4].copy_from_slice(&[c.2, c.1, c.0, alpha]);
        }
    }
    px
}

/// A text's height `px` and how far above its middle the top of its cell is, for the faces used.
fn cell_top(face: &str, px: u32) -> f32 {
    px as f32 * if face == BODY_FACE { 0.70 } else { 0.62 }
}

/// Text at `x` with its middle at `mid`.
#[allow(clippy::too_many_arguments)]
fn text_mid(c: &mut Canvas, x: f32, mid: f32, text: &str, name: &'static str, px: u32, weight: i32, rgb: Rgb) {
    let text = in_chinese(text);
    c.text(x.round() as i32, (mid - cell_top(name, px)).round() as i32, &spaced(text, name), Face::named(name, px, weight), rgb, 0);
}

fn text_mid_right(c: &mut Canvas, right: f32, mid: f32, text: &str, name: &'static str, px: u32, weight: i32, rgb: Rgb) {
    let text = in_chinese(text);
    c.text_right(right.round() as i32, (mid - cell_top(name, px)).round() as i32, &spaced(text, name), Face::named(name, px, weight), rgb, 0);
}

fn width_of(c: &mut Canvas, text: &str, name: &'static str, px: u32, weight: i32) -> f32 {
    let text = in_chinese(text);
    c.text_width(&spaced(text, name), Face::named(name, px, weight)) as f32
}

/// The new look's own words in Chinese, when Chinese is picked ([`chinese`]); the rest as it is.
/// (The rows, values and help the message keys have come from `locales/zh-CN.json`.)
fn in_chinese(text: &str) -> &str {
    if !chinese() {
        return text;
    }
    zh(text).unwrap_or(text)
}

#[rustfmt::skip]
fn zh(text: &str) -> Option<&'static str> {
    Some(match text {
        "DARNER SETTINGS" => "DARNER 设置",
        // Tabs and sections.
        "DISPLAY" => "显示", "GRAPHICS" => "图形", "FRAME GENERATION" => "帧生成", "HUD AND STATS" => "HUD 与统计",
        "CONTROLS" => "控制", "TOOLS" => "工具", "ADVANCED" => "高级", "MENU" => "菜单",
        "IMAGE QUALITY" => "画质", "LIGHTING AND REFLECTIONS" => "光照与反射", "EFFECTS AND UPDATES" => "效果与更新",
        "COMPATIBILITY MODS" => "兼容性模组", "ON-SCREEN INDICATORS" => "屏幕指示", "STATS PANEL (F3)" => "统计面板 (F3)",
        "SECTIONS SHOWN IN F3" => "F3 中显示的部分", "DEVICE AND KEYBOARD" => "设备与键盘", "MOUSE" => "鼠标",
        "CAMERA AND MAP" => "镜头与地图", "SHADERS" => "着色器", "SAVED GAMES" => "存档", "FOLDERS" => "文件夹",
        "GAME AND SETTINGS" => "游戏与设置", "GPU AND VIDEO MEMORY" => "GPU 与显存", "TEXTURES AND TRANSFERS" => "纹理与传输",
        "CONSTANTS AND SYNC" => "常量与同步", "DRAW PROCESSING" => "绘制处理", "INTERNAL OPTIONS" => "内部选项",
        // The foot and the help's parts.
        "RESET ALL" => "全部重置", "RESET TO DEFAULT" => "恢复默认", "SWITCH TAB" => "切换标签", "SELECT" => "选择", "BACK" => "返回",
        "CANCEL" => "取消", "YES" => "是",
        "Options" => "选项",
        "Applies at once." => "立即生效。",
        "Takes effect the next time you launch the game." => "下次启动游戏时生效。",
        "Some changes apply when the game restarts (Tools)." => "部分更改将在重启游戏后生效（工具）。",
        "Saved." => "已保存。",
        "Saved. Applies at the next start." => "已保存，下次启动时生效。",
        "How this menu looks: the new look (tabs, help on the side) or the classic box. Applies at once." => "此菜单的外观：新外观（标签页，帮助在侧边）或经典方框。立即生效。",
        "The size of this menu's text and button prompts. Default: small." => "此菜单文字和按键提示的大小。默认：小。",
        "How much of the game shows through this menu's background. Default: 20%." => "透过此菜单背景可以看到多少游戏画面。默认：20%。",
        // The menu's own rows.
        "Menu style" => "菜单样式", "Interface text size" => "界面文字大小", "Menu background transparency" => "菜单背景透明度",
        "Language" => "语言", "Skip intro videos" => "跳过开场视频", "Preload threads" => "预加载线程",
        // Values.
        "Yes" => "是", "No" => "否", "On" => "开", "Off" => "关", "Auto" => "自动", "Default" => "默认", "Not set" => "未设置",
        "New look" => "新外观", "Classic" => "经典", "System language" => "跟随系统",
        "Small" => "小", "Medium" => "中", "Large" => "大", "Very large" => "特大",
        "0% (solid)" => "0%（不透明）", "No limit" => "无上限", "No cap" => "无上限",
        "Top left" => "左上", "Top right" => "右上", "Bottom left" => "左下", "Bottom right" => "右下",
        "Custom" => "自定义", "Low" => "低", "High" => "高", "Very high" => "很高", "Max (best picture)" => "最高（最佳画质）",
        "Ultra performance" => "极致性能", "Full" => "完整", "Keyboard" => "键盘", "Gamepad" => "手柄",
        "DualSense (native)" => "DualSense（原生）", "Every frame" => "每帧", "Every 4 frames" => "每 4 帧",
        "Left out" => "省略", "Part" => "部分", "Part and buffers" => "部分及缓冲区", "Off (copies)" => "关（复制）",
        "In the Darner folder" => "在 Darner 文件夹中", "Auto (by mode)" => "自动（按模式）",
        "Series S (faster)" => "Series S（更快）",
        _ => return None,
    })
}

/// Text as drawn (kept as a hook: doubled spaces were tried against the game's and looked wrong).
fn spaced<'a>(text: &'a str, name: &str) -> std::borrow::Cow<'a, str> {
    let _ = name;
    text.into()
}

/// `text` broken into lines no wider than `room`.
fn wrap(c: &mut Canvas, text: &str, name: &'static str, px: u32, weight: i32, room: f32) -> Vec<String> {
    let text = in_chinese(text);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let tried = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
        if !line.is_empty() && width_of(c, &tried, name, px, weight) > room {
            lines.push(std::mem::replace(&mut line, word.to_owned()));
        } else {
            line = tried;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    // A word wider than the room (a path) is broken where it fits, after a \ if it can be.
    let mut out = Vec::new();
    for mut line in lines {
        while line.chars().count() > 1 && width_of(c, &line, name, px, weight) > room {
            let chars: Vec<(usize, char)> = line.char_indices().collect();
            let mut fit = 1;
            while fit < chars.len() && width_of(c, &line[..chars[fit].0], name, px, weight) <= room {
                fit += 1;
            }
            let fit = fit.saturating_sub(1).max(1);
            let cut = (1..=fit).rev().find(|&i| chars[i - 1].1 == '\\' && i * 2 > fit).unwrap_or(fit);
            let at = chars[cut].0;
            out.push(line[..at].to_owned());
            line = line[at..].to_owned();
        }
        out.push(line);
    }
    out
}

/// A line of the list as it is laid out.
enum Placed {
    Heading(String),
    Row { row: usize, label: String, value: String, control: Control, values: Vec<String>, dim: bool, pending: bool },
    Line { index: usize, label: String, value: String, strong: bool },
    Lead(String),
}

/// Tests only: other words in the menu's places (a page of the game's own settings written
/// out), to lay the picture over a capture of it and see the measures match.
#[cfg(test)]
pub(super) struct Mock {
    pub title: &'static str,
    pub tabs: Vec<&'static str>,
    pub tab: usize,
    pub placed: Vec<Placed>,
    pub picked: usize,
    pub help: (String, String),
}

#[cfg(test)]
thread_local! {
    pub(super) static MOCK: std::cell::RefCell<Option<Mock>> = const { std::cell::RefCell::new(None) };
}

/// What the menu shows now, in the new look: the picture, where its parts are, and how far the
/// list is scrolled.
fn render(m: &Menu, size: (u32, u32), scroll: f32, background_cache: &mut Option<((u32, u32, u8), Vec<u8>)>) -> Option<(Canvas, Vec<(Rect, Hit)>, f32)> {
    let g_state = m.look.as_ref()?;
    let (w, h) = size;
    let es = m.es();
    m.look_language();
    let mut geo = Geo::of(size);
    geo.text = text_scale(m.value(TEXT));
    let see: f32 = match m.value(SEE) {
        "" => SEE_DEFAULT,
        v => v.trim().parse().unwrap_or(SEE_DEFAULT),
    };
    let alpha = (255.0 * (1.0 - see.clamp(0.0, 100.0) / 100.0)).round().clamp(1.0, 255.0) as u8;
    let mut c = Canvas::new(w, h)?;
    if background_cache.as_ref().is_none_or(|(key, _)| *key != (w, h, alpha)) {
        *background_cache = Some(((w, h, alpha), background(size, alpha)));
    }
    if let Some((_, bg)) = background_cache.as_ref() {
        c.bgra_mut().copy_from_slice(bg);
    }
    let mut hits: Vec<(Rect, Hit)> = Vec::new();
    #[cfg(test)]
    let mock: Option<Mock> = MOCK.with(|m| m.borrow_mut().take());
    #[cfg(not(test))]
    let mock: Option<()> = None;

    // The title and the tabs.
    #[allow(unused_mut)]
    let mut title = if es { "DARNER AJUSTES" } else { "DARNER SETTINGS" };
    #[allow(unused_mut)]
    let mut cur_tab = g_state.tab;
    #[cfg(test)]
    if let Some(mk) = mock.as_ref() {
        title = mk.title;
        cur_tab = mk.tab;
    }
    text_mid(&mut c, geo.x(33.0), geo.y(45.0), title, TITLE_FACE, geo.px(37.0), 400, WHITE);
    let tab_px = geo.px(27.0);
    #[allow(unused_mut)]
    let mut names: Vec<&str> = (0..TABS.len()).map(|t| tab_name(t, es)).collect();
    #[cfg(test)]
    if let Some(mk) = mock.as_ref() {
        names = mk.tabs.clone();
    }
    // As the game's own tab bar (03-12): a narrow strip over the list's width, each tab a light
    // see-through block as wide as its name, cut slanted at both sides with a gap between, the
    // tab shown white with dark letters. What does not fit is hidden, faded out where it begins;
    // the strip slides so the tab shown is in sight. The keys that turn the tabs (LB / RB,
    // L1 / R1, or Q / E) at both ends.
    let (ty0, ty1) = (geo.y(77.0), geo.y(112.0));
    let line_t = geo.s(1.5).max(1.0);
    let dualsense = m.value("DARNER_CONTROLS") == "dualsense";
    let (key_l, key_r) = match (g_state.pad, dualsense) {
        (true, true) => ("L1", "R1"),
        (true, false) => ("LB", "RB"),
        (false, _) => ("Q", "E"),
    };
    let tmid = (ty0 + ty1) / 2.0;
    let (room0, room1) = (geo.x(76.0), geo.x(985.0));
    let (pad_x, gap, slant, fade) = (geo.s(15.0), geo.s(6.0), geo.s(6.0), geo.s(56.0));
    let widths: Vec<f32> = names.iter().map(|n| width_of(&mut c, n, TITLE_FACE, tab_px, 400) + 2.0 * pad_x).collect();
    let mut starts = Vec::with_capacity(widths.len());
    let mut x = 0.0;
    for w in &widths {
        starts.push(x);
        x += w + gap;
    }
    let row_len = x - gap;
    let room = room1 - room0;
    // The tab shown in sight, with a little of the next one past the fade when there is one.
    let shown_end = starts[cur_tab] + widths[cur_tab] + if cur_tab + 1 < widths.len() { fade } else { 0.0 };
    let shift = (shown_end - room).max(0.0).min((row_len - room).max(0.0));
    // The strip's ground as it is before the tabs: what hidden parts and the fade go back to.
    let (sx0, sx1) = ((room0 - slant * 2.0).max(0.0) as u32, ((room1 + slant * 2.0 + geo.s(400.0)) as u32).min(w));
    let (sy0, sy1) = ((ty0.floor() as u32).saturating_sub(1), (ty1.ceil() as u32 + 1).min(h));
    let bits = c.bgra();
    // Whole pixels, the see-through byte with them: in the game the strip's ground is the
    // picture under the menu, and a colour put back solid left an opaque block (03-12).
    let ground: Vec<[u8; 4]> = (sy0..sy1).flat_map(|y| (sx0..sx1).map(move |x| (x, y))).map(|(x, y)| {
        let i = ((y * w + x) * 4) as usize;
        [bits[i], bits[i + 1], bits[i + 2], bits[i + 3]]
    }).collect();
    for (t, name) in names.iter().enumerate() {
        let x0 = room0 + starts[t] - shift;
        let x1 = x0 + widths[t];
        if x1 <= room0 - slant || x0 >= room1 + slant {
            continue;
        }
        let active = t == cur_tab;
        {
            let mut p = Paint::of(&mut c);
            let (h, s) = (ty1 - ty0, slant);
            // Both sides lean as "/": the bottom further left than the top.
            p.shape((x0 - s, ty0, x1 + s, ty1), WHITE, if active { 1.0 } else { 0.16 }, !active, |px, py| {
                let off = s * ((py - ty0) / h - 0.5);
                (x0 - off - px).max(px - (x1 - off)).max(ty0 - py).max(py - ty1)
            });
        }
        let tw = width_of(&mut c, name, TITLE_FACE, tab_px, 400);
        text_mid(&mut c, x0 + (widths[t] - tw) / 2.0, tmid, name, TITLE_FACE, tab_px, 400, if active { INK } else { WHITE });
        hits.push((Rect { x0: x0.max(room0), y0: ty0, x1: x1.min(room1), y1: ty1 }, Hit::Tab(t)));
    }
    // Past the ends: the ground again; just inside an end with more hidden past it, a fade to it.
    let (hidden_l, hidden_r) = (shift > 0.5, row_len - shift > room + 0.5);
    {
        let out = c.bgra_mut();
        for y in sy0..sy1 {
            for x in sx0..sx1 {
                let fx = x as f32 + 0.5;
                let back = if fx < room0 || fx > room1 {
                    1.0
                } else if hidden_r && fx > room1 - fade {
                    (fx - (room1 - fade)) / fade
                } else if hidden_l && fx < room0 + fade {
                    ((room0 + fade) - fx) / fade
                } else {
                    0.0
                };
                if back > 0.0 {
                    let g = ground[((y - sy0) * (sx1 - sx0) + (x - sx0)) as usize];
                    let (i, k) = (((y * w + x) * 4) as usize, back.min(1.0));
                    for b in 0..3 {
                        out[i + b] = (f32::from(out[i + b]) * (1.0 - k) + f32::from(g[b]) * k).round() as u8;
                    }
                    // GDI's letters leave the see-through byte at 0: mixed, the game showed
                    // through the faded letters in dark blots. The ground's is kept.
                    out[i + 3] = g[3].max(out[i + 3]);
                }
            }
        }
    }
    let right_key = (room0 + row_len.min(room) + geo.s(35.0)).min(room1 + geo.s(35.0));
    for (k, x) in [(key_l, geo.x(48.0)), (key_r, right_key)] {
        let kpx = geo.px(19.0);
        let kw = width_of(&mut c, k, HEAD_FACE, kpx, 700);
        let (w, h) = ((kw + geo.s(12.0)).max(geo.s(30.0)), geo.s(22.0));
        {
            let mut p = Paint::of(&mut c);
            p.rect(x - w / 2.0, tmid - h / 2.0, x + w / 2.0, tmid + h / 2.0, WHITE, 1.0, true);
        }
        text_mid(&mut c, x - kw / 2.0, tmid, k, HEAD_FACE, kpx, 700, INK);
    }

    // The list: the tab's sections, or the list a row opened.
    let (heading_px, label_px, help_px) = (geo.px(35.0), geo.px(24.0), geo.px(25.0));
    let sub = m.picking || m.binds.is_some();
    let mut placed: Vec<Placed> = Vec::new();
    let picked_row: Option<usize>;
    let (help_title, help_text, options, mut help_note): (String, String, Vec<(String, bool)>, Vec<String>);
    #[cfg(test)]
    let mocked = mock.is_some();
    #[cfg(not(test))]
    let mocked = mock.is_some();
    if mocked {
        #[cfg(test)]
        {
            let mk = mock.unwrap();
            placed = mk.placed;
            picked_row = Some(mk.picked);
            (help_title, help_text) = mk.help;
            options = Vec::new();
            help_note = Vec::new();
        }
        #[cfg(not(test))]
        unreachable!()
    } else if sub {
        let view = m.view();
        let (_, visible) = m.visible_layout();
        placed.push(Placed::Heading(sentence(view.title).to_uppercase()));
        if let Some(lead) = view.lead {
            placed.push(Placed::Lead(sentence(lead)));
        }
        for (i, row) in view.rows.iter().enumerate() {
            let index = visible.get(i).copied().unwrap_or(i);
            placed.push(match row {
                Row::Bind { label, value } => Placed::Line { index, label: sentence(label), value: value.clone(), strong: false },
                Row::Line { text, strong, .. } => Placed::Line { index, label: if index >= visible.len().max(1) || text.chars().all(|c| !c.is_lowercase()) { sentence(text) } else { text.clone() }, value: String::new(), strong: *strong },
                Row::Setting { label, value, .. } => Placed::Line { index, label: sentence(label), value: value.clone(), strong: false },
            });
        }
        picked_row = view.picked.and_then(|p| visible.get(p).copied());
        help_title = sentence(view.title).to_uppercase();
        help_text = sentence(&view.about.iter().filter(|l| !l.is_empty()).copied().collect::<Vec<_>>().join(" "));
        options = Vec::new();
        help_note = if m.note.is_empty() { Vec::new() } else { vec![sentence(menu_words(&m.note))] };
        // In the list of saves: the picked zip's full path (as it is spelt, not as a sentence).
        if m.picking && let Some(share) = crate::save_share::share() {
            help_note.push(match m.imports.get(m.import_at) {
                Some(f) => format!("{}: {}", if es { "Archivo" } else { "File" }, share.join(f).display()),
                None => format!("{}: {}", if es { "Carpeta" } else { "Folder" }, share.display()),
            });
        }
    } else {
        let tab = g_state.tab;
        let rows = m.look_rows(tab);
        for (si, s) in TABS[tab].sections.iter().enumerate() {
            let in_it: Vec<usize> = s.rows.iter().filter_map(|e| row_of(*e)).filter(|r| rows.contains(r)).collect();
            if in_it.is_empty() {
                continue;
            }
            let title = match (si, if es { s.es } else { s.en }) {
                (_, "") => tab_name(tab, es).to_owned(),
                (_, t) => t.to_owned(),
            };
            placed.push(Placed::Heading(title));
            for row in in_it {
                placed.push(row_placed(m, row, es));
            }
        }
        picked_row = Some(m.at);
        let (t, d, o, n) = help_of(m, es);
        help_title = t;
        help_text = d;
        options = o;
        help_note = n;
    }

    // Measures of the list, then the scroll that keeps the row picked in sight.
    let (top, bottom) = (171.0, 850.0);
    // Measured on the game's (03-12): rows always 68 high (the list scrolls),
    // a heading 68 high with 30 before it.
    let lay_out = |row_h: f32| {
        let mut ys: Vec<(f32, f32)> = Vec::with_capacity(placed.len());
        let mut y = top;
        for (i, p) in placed.iter().enumerate() {
            let h = if matches!(p, Placed::Heading(_)) {
                if i > 0 {
                    y += 30.0;
                }
                68.0
            } else {
                row_h
            };
            ys.push((y, y + h));
            y += h;
        }
        (ys, y)
    };
    let (ys, content_end) = lay_out(68.0);
    let mut scroll = scroll.clamp(0.0, (content_end - bottom).max(0.0));
    if let Some(at) = placed.iter().position(|p| match p {
        Placed::Row { row, .. } => Some(*row) == picked_row,
        Placed::Line { index, .. } => Some(*index) == picked_row,
        _ => false,
    }) {
        // With its heading when it is the first of a section.
        let first = if at > 0 && matches!(placed[at - 1], Placed::Heading(_)) { at - 1 } else { at };
        if ys[first].0 - scroll < top {
            scroll = ys[first].0 - top;
        }
        if ys[at].1 - scroll > bottom {
            scroll = ys[at].1 - bottom;
        }
    }
    scroll = scroll.clamp(0.0, (content_end - bottom).max(0.0));

    let (lx0, lx1) = (33.0, 970.0);
    let arrow_right = 925.0;
    let mut list_end = top;
    for (i, (p, &(y0, y1))) in placed.iter().zip(&ys).enumerate() {
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            continue;
        }
        // A heading is not left at the foot without its first row.
        if matches!(p, Placed::Heading(_)) && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > bottom + 0.5) {
            continue;
        }
        list_end = list_end.max(y1);
        let mid = geo.y((y0 + y1) / 2.0);
        match p {
            Placed::Heading(title) => {
                // No line under it, as the game's.
                text_mid(&mut c, geo.x(lx0), geo.y(y0 + 35.0), title, HEAD_FACE, heading_px, 400, WHITE);
            }
            Placed::Lead(text) => {
                text_mid(&mut c, geo.x(lx0 + 16.0), mid, text, BODY_FACE, label_px, 400, PINK);
            }
            Placed::Row { row, label, value, control, values, dim, pending } => {
                let picked = Some(*row) == picked_row;
                let ink = if picked { INK } else if *dim { DIM } else { WHITE };
                {
                    let mut pt = Paint::of(&mut c);
                    if picked {
                        pt.gradient(geo.x(lx0), geo.y(y0 + 2.0), geo.x(lx1), geo.y(y1 - 2.0), IVORY, LILAC);
                    } else {
                        pt.rect(geo.x(lx0), geo.y(y1) - line_t, geo.x(950.0), geo.y(y1), WHITE, 0.18, false);
                    }
                    if *pending {
                        pt.disc(geo.x(lx0 + 7.0), mid, geo.s(3.5), PINK, 1.0, true);
                    }
                }
                let label_room = geo.s(if matches!(control, Control::Open) { 820.0 } else { 520.0 });
                let label = c.fitted(label, Face::named(BODY_FACE, label_px, 400), label_room as i32).to_owned();
                text_mid(&mut c, geo.x(lx0 + 16.0), mid, &label, BODY_FACE, label_px, 400, ink);
                let label_end = geo.x(lx0 + 16.0) + width_of(&mut c, &label, BODY_FACE, label_px, 400);
                let split = draw_control(&mut c, geo, *control, value, values, mid, arrow_right, picked, *dim, es, label_px, label_end);
                hits.push((geo.rect(lx0, y0, lx1, y1), Hit::Row(*row, true)));
                if split > 0.0 {
                    // Left of where the control turns (draw_control) steps back.
                    hits.insert(hits.len() - 1, (Rect { x0: geo.x(lx0), y0: geo.y(y0), x1: split, y1: geo.y(y1) }, Hit::Row(*row, false)));
                }
            }
            Placed::Line { index, label, value, strong } => {
                let picked = Some(*index) == picked_row;
                {
                    let mut pt = Paint::of(&mut c);
                    if picked {
                        pt.gradient(geo.x(lx0), geo.y(y0 + 2.0), geo.x(lx1), geo.y(y1 - 2.0), IVORY, LILAC);
                    } else {
                        pt.rect(geo.x(lx0), geo.y(y1) - line_t, geo.x(950.0), geo.y(y1), WHITE, 0.18, false);
                    }
                }
                let ink = if picked { INK } else { WHITE };
                let label = c.fitted(label, Face::named(BODY_FACE, label_px, if *strong { 600 } else { 400 }), geo.s(600.0) as i32).to_owned();
                text_mid(&mut c, geo.x(lx0 + 16.0), mid, &label, BODY_FACE, label_px, if *strong { 600 } else { 400 }, ink);
                if !value.is_empty() {
                    let value = c.fitted(value, Face::named(BODY_FACE, label_px, 400), geo.s(330.0) as i32).to_owned();
                    text_mid_right(&mut c, geo.x(arrow_right + 10.0), mid, &value, BODY_FACE, label_px, 400, if picked { INK } else { PINK });
                }
                hits.push((geo.rect(lx0, y0, lx1, y1), Hit::Row(*index, true)));
            }
        }
    }
    // Where the row picked is in the list, under it at the left: "17 / 24", as the game's.
    {
        let rows: Vec<bool> = placed.iter().filter_map(|p| match p {
            Placed::Row { row, .. } => Some(Some(*row) == picked_row),
            Placed::Line { index, .. } => Some(Some(*index) == picked_row),
            _ => None,
        }).collect();
        if let Some(at) = rows.iter().position(|&b| b) {
            let (cpx, cy) = (geo.px(23.0), geo.y(879.0));
            let here = format!("{}", at + 1);
            let rest = format!("  /  {}", rows.len());
            text_mid(&mut c, geo.x(lx0), cy, &here, BODY_FACE, cpx, 400, WHITE);
            let hw = width_of(&mut c, &here, BODY_FACE, cpx, 400);
            text_mid(&mut c, geo.x(lx0) + hw, cy, &rest, BODY_FACE, cpx, 400, DIM);
        }
    }
    // More above or below: a thin bar at the list's right, as the game's own (03-12): no track,
    // only a light see-through block as long as the part shown, where it is in the list.
    {
        let mut pt = Paint::of(&mut c);
        let total = content_end - top;
        if total > bottom - top + 0.5 {
            // One thin line only: no track under it, no other line beside it.
            // Measured on the game's (03-12): 7 wide, 7 right of the rows, its run from the
            // first heading's top (60 above the list) to the list's foot.
            let (bx0, bx1) = (geo.x(978.0), geo.x(985.0));
            let (run0, run1) = (top, bottom);
            let shown = (bottom - top) / total;
            let t0 = run0 + (run1 - run0) * (scroll / total);
            let t1 = (t0 + (run1 - run0) * shown).min(run1);
            pt.rect(bx0, geo.y(t0), bx1, geo.y(t1), WHITE, 0.3, true);
        }
    }

    // The help on the right.
    // Measured on the game's (03-12): from x 1182, the title level with the first heading, a
    // pink line under it, then the text 39 a line.
    let (hx0, hx1) = (1182.0, 1869.0);
    let mut hy = top;
    text_mid(&mut c, geo.x(hx0), geo.y(hy + 35.0), &help_title, HEAD_FACE, heading_px, 400, WHITE);
    {
        let mut pt = Paint::of(&mut c);
        pt.rect(geo.x(hx0), geo.y(hy + 63.0), geo.x(hx1), geo.y(hy + 63.0) + line_t, PINK, 0.9, false);
    }
    hy += 109.0;
    let step = 39.0;
    for line in wrap(&mut c, &help_text, BODY_FACE, help_px, 400, geo.s(hx1 - hx0)) {
        text_mid(&mut c, geo.x(hx0), geo.y(hy), &line, BODY_FACE, help_px, 400, WHITE);
        hy += step;
    }
    if !options.is_empty() {
        hy += 18.0;
        text_mid(&mut c, geo.x(hx0), geo.y(hy), if es { "Opciones" } else { "Options" }, BODY_FACE, help_px, 600, WHITE);
        hy += 40.0;
        for (o, current) in &options {
            if hy > 960.0 {
                break;
            }
            text_mid(&mut c, geo.x(hx0 + 26.0), geo.y(hy), o, BODY_FACE, help_px, if *current { 600 } else { 400 }, if *current { IVORY } else { WHITE });
            hy += 38.0;
        }
    }
    if !help_note.is_empty() {
        hy += 18.0;
        for note in &help_note {
            // A line after a tab: plain help under the pink warning, in white.
            let (warn, plain) = note.split_once('\t').unwrap_or((note.as_str(), ""));
            for (part, ink, px) in [(warn, PINK, geo.px(23.0)), (plain, WHITE, help_px)] {
            for line in wrap(&mut c, part, BODY_FACE, px, 400, geo.s(hx1 - hx0)) {
                if hy > 990.0 {
                    break;
                }
                text_mid(&mut c, geo.x(hx0), geo.y(hy), &line, BODY_FACE, px, 400, ink);
                hy += step;
            }
            }
        }
    }

    // The foot: what the menu says, and the buttons.
    let foot_mid = geo.y(1036.0);
    let foot_px = geo.px(30.0);
    // (Drawn after the buttons: beside them where it fits, else on a line of its own above them.)
    let foot_note = if !m.note.is_empty() && !sub {
        Some(if es { note_es(menu_words(&m.note)) } else { sentence(menu_words(&m.note)) })
    } else if !sub && pending_restart(m) {
        Some(if es { "Hay cambios que se aplican al reiniciar el juego (Herramientas)." } else { "Some changes apply when the game restarts (Tools)." }.to_owned())
    } else {
        None
    };
    let dualsense = m.value("DARNER_CONTROLS") == "dualsense";
    // The tabs' keys first, so a first look tells how to reach the other six.
    let buttons: [(&str, char); 5] = if es {
        [("RESTABLECER TODO", 'Y'), ("RESTABLECER AL VALOR POR DEFECTO", 'X'), ("CAMBIAR PESTAÑA", 'T'), ("SELECCIONAR", 'A'), ("VOLVER", 'B')]
    } else {
        [("RESET ALL", 'Y'), ("RESET TO DEFAULT", 'X'), ("SWITCH TAB", 'T'), ("SELECT", 'A'), ("BACK", 'B')]
    };
    let fill = Menu::hold_fill(g_state);
    let mut right = geo.x(1884.0);
    for (word, key) in buttons.iter().rev() {
        let f = if *key == 'Y' { fill } else { 0.0 };
        right = foot_button(&mut c, geo, right, foot_mid, word, *key, g_state.pad, dualsense, foot_px, f);
        right -= geo.s(36.0);
    }
    if let Some(note) = foot_note {
        let face = Face::named(BODY_FACE, geo.px(24.0), 400);
        let beside = right as i32 - geo.x(33.0) as i32;
        let (mid, room) = if c.text_width(&note, face) <= beside { (foot_mid, beside) } else { (geo.y(990.0), geo.s(1851.0) as i32) };
        let note = c.fitted(&note, face, room).to_owned();
        text_mid(&mut c, geo.x(33.0), mid, &note, BODY_FACE, geo.px(24.0), 400, PINK);
    }

    // The confirmation over all of it.
    if let Some((action, on)) = g_state.confirm {
        let (name, _, what, button) = action_words(action, es);
        let (bx0, by0, bx1, by1) = (560.0, 360.0, 1360.0, 700.0);
        {
            let mut pt = Paint::of(&mut c);
            // The rest dimmed under it.
            pt.rect(0.0, 0.0, w as f32, h as f32, (0x18, 0x08, 0x20), 0.45, true);
            pt.rect(geo.x(bx0), geo.y(by0), geo.x(bx1), geo.y(by1), DARK, 1.0, true);
            pt.outline(geo.x(bx0), geo.y(by0), geo.x(bx1), geo.y(by1), line_t, WHITE, 0.35);
        }
        text_mid(&mut c, geo.x(bx0 + 40.0), geo.y(by0 + 48.0), &name.to_uppercase(), HEAD_FACE, heading_px, 400, WHITE);
        let mut yy = by0 + 110.0;
        for line in wrap(&mut c, what, BODY_FACE, help_px, 400, geo.s(bx1 - bx0 - 80.0)) {
            text_mid(&mut c, geo.x(bx0 + 40.0), geo.y(yy), &line, BODY_FACE, help_px, 400, WHITE);
            yy += 34.0;
        }
        let cancel = if es { "CANCELAR" } else { "CANCEL" };
        let bw = 260.0;
        let (c0, c1) = (bx1 - 40.0 - 2.0 * bw - 20.0, bx1 - 40.0 - bw);
        for (label, x0, is_do) in [(cancel, c0, false), (button, c1, true)] {
            let focused = on == is_do;
            let (y0, y1) = (by1 - 90.0, by1 - 34.0);
            {
                let mut pt = Paint::of(&mut c);
                if focused {
                    pt.gradient(geo.x(x0), geo.y(y0), geo.x(x0 + bw), geo.y(y1), IVORY, LILAC);
                } else {
                    pt.outline(geo.x(x0), geo.y(y0), geo.x(x0 + bw), geo.y(y1), line_t, WHITE, 0.5);
                }
            }
            let tw = width_of(&mut c, label, TITLE_FACE, tab_px, 700);
            text_mid(&mut c, geo.x(x0) + (geo.s(bw) - tw) / 2.0, geo.y((y0 + y1) / 2.0), label, TITLE_FACE, tab_px, 700, if focused { INK } else { WHITE });
            hits.push((geo.rect(x0, y0, x0 + bw, y1), if is_do { Hit::Confirm } else { Hit::Cancel }));
        }
    }
    // Reset the tab? Over all of it, as the game asks.
    if g_state.ask_reset {
        {
            let mut pt = Paint::of(&mut c);
            pt.rect(0.0, 0.0, w as f32, h as f32, (0x72, 0x3A, 0x60), 1.0, true);
        }
        let (title, what) = if es {
            ("¿RESTABLECER LOS AJUSTES POR DEFECTO?", "Se restablecerán los valores por defecto para los ajustes de esta sección.")
        } else {
            ("RESET SETTINGS TO DEFAULT?", "The settings in this section will be set back to their defaults.")
        };
        let big = geo.px(80.0);
        let mut yy = 448.0;
        for line in wrap(&mut c, title, HEAD_FACE, big, 400, geo.s(900.0)) {
            text_mid(&mut c, geo.x(480.0), geo.y(yy), &line, HEAD_FACE, big, 400, WHITE);
            yy += 86.0;
        }
        let ly = yy - 86.0 + 53.0;
        {
            let mut pt = Paint::of(&mut c);
            pt.gradient(geo.x(480.0), geo.y(ly), geo.x(1130.0), geo.y(ly) + geo.s(2.0).max(1.0), PINK, mix_rgb(PINK, (0x72, 0x3A, 0x60), 0.8));
        }
        let mut ty = ly + 45.0;
        for line in wrap(&mut c, what, BODY_FACE, help_px, 400, geo.s(620.0)) {
            text_mid(&mut c, geo.x(480.0), geo.y(ty), &line, BODY_FACE, help_px, 400, WHITE);
            ty += 39.0;
        }
        let (yes, no) = if es { ("SÍ", "NO") } else { ("YES", "NO") };
        let mut right = geo.x(1884.0);
        right = foot_button(&mut c, geo, right, foot_mid, no, 'B', g_state.pad, dualsense, foot_px, 0.0);
        right -= geo.s(36.0);
        foot_button(&mut c, geo, right, foot_mid, yes, 'A', g_state.pad, dualsense, foot_px, 0.0);
    }
    Some((c, hits, scroll))
}

/// A row of a tab as it is laid out.
fn row_placed(m: &Menu, row: usize, es: bool) -> Placed {
    if let Some(item) = ITEMS.get(row) {
        let value = &m.values[row];
        let shown_caps = match m.preset_pick.as_ref().filter(|_| item.var == PRESET) {
            Some(pick) => shown_value(item, pick),
            None => shown_value(item, value),
        };
        let mut shown = value_text(item.var, &shown_caps, es);
        if item.var == PRESET && m.preset_pick.is_some() {
            shown.push_str(if es { " · Intro" } else { " · Enter" });
        }
        let control = control(item, value);
        let values = if matches!(control, Control::Choice) { item.values().iter().map(|(_, s)| value_text(item.var, s, es)).collect() } else { Vec::new() };
        let dim = dimmed(m, item.var);
        let pending = *value != m.started[row] && !live(item);
        Placed::Row { row, label: row_name(item, es), value: shown, control, values, dim, pending }
    } else {
        let action = row - ITEMS.len();
        Placed::Row { row, label: action_words(action, es).0.to_owned(), value: String::new(), control: Control::Open, values: Vec::new(), dim: false, pending: false }
    }
}

/// A setting that does nothing as the others are set: shown dimmed, the help says why.
fn dimmed(m: &Menu, var: &str) -> bool {
    match var {
        SHARPEN | SHARPENER => matches!(m.value(DLSS), "" | "off"),
        "DARNER_MENU_FG_TYPE" | "DARNER_MOVIE_GATE" => matches!(m.value(FRAMEGEN), "" | "0"),
        FORCE_MFG => m.value(MFG) != "1",
        "DARNER_PANEL_SEE" | "DARNER_PANEL_FPS" | "DARNER_PANEL_GAME" | "DARNER_PANEL_PICTURE" | "DARNER_PANEL_GPU" | "DARNER_PANEL_MEMORY"
        | "DARNER_PANEL_CPU" | "DARNER_PANEL_SPECS" | "DARNER_PANEL_GRAPHS" | "DARNER_PANEL_COST" => m.value("DARNER_PANEL") != "1",
        "DARNER_PROBE_NEUTRAL" => m.value(RT) != "off" && !m.value(RT).is_empty() || m.value("DARNER_AMBIENT").is_empty(),
        _ => false,
    }
}

/// Why a dimmed setting does nothing now.
fn dimmed_why(var: &str, es: bool) -> &'static str {
    match (var, es) {
        (SHARPEN | SHARPENER, false) => "Needs DLSS on (Graphics › DLSS mode).",
        (SHARPEN | SHARPENER, true) => "Necesita DLSS activado (Gráficos › Modo DLSS).",
        ("DARNER_MENU_FG_TYPE" | "DARNER_MOVIE_GATE", false) => "Frame generation is off (Multiplier).",
        ("DARNER_MENU_FG_TYPE" | "DARNER_MOVIE_GATE", true) => "La generación de fotogramas está desactivada (Multiplicador).",
        (FORCE_MFG, false) => "Needs MFG Unlocker on.",
        (FORCE_MFG, true) => "Necesita MFG Unlocker activado.",
        ("DARNER_PROBE_NEUTRAL", false) => "No effect with ray tracing on or the light estimate off.",
        ("DARNER_PROBE_NEUTRAL", true) => "Sin efecto con trazado de rayos o sin estimación de luz.",
        (_, false) => "The F3 panel is off (Show F3 panel).",
        (_, true) => "El panel F3 está desactivado (Mostrar panel F3).",
    }
}

/// What the menu says at its foot (menu.rs, in English capitals), in Spanish; any other as a sentence.
fn note_es(note: &str) -> String {
    let fixed = match note {
        "SAVED. ON NOW" => "Guardado. Ya está aplicado.",
        "ALREADY AT THE DEFAULTS" => "Ya está en los valores por defecto.",
        "DEFAULTS BACK. ON NOW" => "Valores por defecto restablecidos y aplicados.",
        "DEFAULTS BACK. SOME ON AT THE NEXT START" => "Valores por defecto restablecidos. Algunos se aplican en el próximo arranque.",
        "SAVED" => "Guardado.",
        "SAVED. APPLIES AT THE NEXT START" => "Guardado. Se aplica en el próximo arranque.",
        "SAVED. APPLIES WHEN DARNER.EXE STARTS THE GAME" => "Guardado. Se aplica cuando darner.exe arranque el juego.",
        "SAVED. START THE LAUNCHER AGAIN YOURSELF" => "Guardado. Vuelve a abrir el lanzador tú.",
        "SAVED, BUT THE RESTART FAILED" => "Guardado, pero no se pudo reiniciar.",
        "NO FOLDER FOR THE SETTINGS FILE" => "No hay carpeta para el archivo de ajustes.",
        "COULD NOT SAVE THE FOLDERS" => "No se pudieron guardar las carpetas.",
        "COULD NOT SAVE THE SETTINGS FILE" => "No se pudo guardar el archivo de ajustes.",
        "COULD NOT RESET THE SETTINGS FILE" => "No se pudo restablecer el archivo de ajustes.",
        "RESET. PLAY DEFAULTS AT THE NEXT START" => "Restablecido. Los valores predeterminados vuelven en el próximo arranque.",
        "SAVE FOLDERS NOT KNOWN IN THIS START" => "En este arranque no se conocen las carpetas de partidas.",
        "NO SAVE TO IMPORT: PUT ONE IN SAVES FIRST" => "No hay partida que importar: pon una en Saves primero.",
        "IMPORTED, BUT THE RESTART FAILED: CLOSE THE GAME NOW" => "Importada, pero no se pudo reiniciar: cierra el juego ahora.",
        "WARMED UP, BUT THE MARK WOULD NOT WRITE: THIS RUN GOES ON" => "Shaders preparados, pero no se pudo guardar la marca: la partida sigue.",
        "COULD NOT SAVE BINDINGS.INI" => "No se pudo guardar bindings.ini.",
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.to_owned();
    }
    if let Some(name) = note.strip_prefix("EXPORTED TO SAVES: ") {
        return format!("Exportada a Saves: {}", name.to_lowercase());
    }
    if let Some(key) = note.strip_prefix("PRESS A KEY OR MOUSE BUTTON: ") {
        return format!("Pulsa una tecla o un botón del ratón: {}", sentence(key));
    }
    sentence(note)
}

/// The DLSS files missing: a short warning, then (after a tab) what to do with the launcher in use
/// (`DARNER_MENU_PLAY` is set by Darner Play).
fn dlss_missing(es: bool) -> String {
    let play = std::env::var_os("DARNER_MENU_PLAY").is_some();
    match (es, play) {
        (true, true) => "Faltan los archivos de NVIDIA DLSS (≈70 MB).\tGuarda y reinicia ahora para descargarlos.",
        (true, false) => "Faltan los archivos de NVIDIA DLSS (≈70 MB).\tEjecuta Get-NVIDIA-DLSS.cmd en la carpeta de Darner.",
        (false, true) => "NVIDIA DLSS files are missing (≈70 MB).\tSave and restart now to download them.",
        (false, false) => "NVIDIA DLSS files are missing (≈70 MB).\tRun Get-NVIDIA-DLSS.cmd in the Darner folder.",
    }
    .to_owned()
}

/// The menu's own warnings (menu.rs, in English capitals) in Spanish.
fn warning_es(about: &[&str; 3]) -> String {
    let first = about[0];
    let es = if first.starts_with("NVIDIA DLSS FILES MISSING") {
        return dlss_missing(true)
    } else if first.starts_with("RESTART REQUIRED TO ENABLE FRAME") {
        "Hay que reiniciar para activar la generación de fotogramas: esta sesión empezó sin ella. Guardar y reiniciar ahora la activa. Después cambia, o se desactiva, al momento."
    } else if first.starts_with("THIS DISPLAY CAN DO HDR") {
        "Esta pantalla admite HDR, pero el HDR está desactivado en Windows. Actívalo (Win+Alt+B, o Configuración > Pantalla > HDR); si no, el juego se ve en SDR, como indica esta fila."
    } else if first.starts_with("THIS DISPLAY CANNOT DO HDR") {
        "Esta pantalla no admite HDR: el juego se ve en SDR, como indica esta fila."
    } else if let Some(rest) = first.strip_prefix("THIS DISPLAY: HDR IS ON IN WINDOWS, PEAK ") {
        let nits = rest.trim_end_matches(" NITS.");
        return format!("Esta pantalla: HDR activado en Windows, pico de {nits} nits. Activado: el juego se ve en HDR. Desactivado: SDR, como antes.");
    } else {
        // The rest only repeat the row's own help, which is already in Spanish.
        return String::new();
    };
    es.to_owned()
}

/// Whether a setting changed in this run applies only at the next start.
fn pending_restart(m: &Menu) -> bool {
    ITEMS.iter().enumerate().any(|(i, item)| m.values[i] != m.started[i] && !live(item) && item.var != PAGE && item.var != PRESET && item.var != HOME_ROW && item.var != CACHE_ROW)
}

/// The help of the row picked: its title, what it does, its options (the one set marked), and
/// notes (a restart needed, why it is dimmed, the menu's own warnings).
fn help_of(m: &Menu, es: bool) -> (String, String, Vec<(String, bool)>, Vec<String>) {
    let mut notes = Vec::new();
    if let Some(item) = ITEMS.get(m.at) {
        let title = row_name(item, es).to_uppercase();
        let mut text = if es { help_es(item.var).to_owned() } else { help_en(item.var) };
        if text.is_empty() {
            text = help_en(item.var);
        }
        // In Chinese: the menu's own translated help, where it has one.
        let keys = about_item(item.var);
        if !es && chinese() && keys.iter().any(|l| l.starts_with("menu.")) {
            text = keys.iter().filter(|l| !l.is_empty()).map(|l| menu_words(l)).collect::<Vec<_>>().join("");
        }
        let control = control(item, &m.values[m.at]);
        let options = if matches!(control, Control::Choice) && item.values().len() <= 8 {
            let now = index_of(item, m.preset_pick.as_deref().filter(|_| item.var == PRESET).unwrap_or(&m.values[m.at]));
            let mut o: Vec<(String, bool)> = item.values().iter().enumerate().map(|(i, (_, s))| (value_text(item.var, s, es), Some(i) == now)).collect();
            if item.var == "DARNER_MENU_FPS" {
                o.reverse(); // 30, 60, 120, no limit
            }
            o
        } else {
            Vec::new()
        };
        if dimmed(m, item.var) {
            notes.push(dimmed_why(item.var, es).to_owned());
        }
        // The menu's own warnings (DLSS files missing, frame generation needing a restart, HDR).
        let (about, _) = m.about(std::env::var_os("DARNER_STREAMLINE_DIR").is_some());
        if about[0].starts_with("NVIDIA DLSS FILES MISSING") {
            notes.push(dlss_missing(es));
        } else if about != about_item(item.var) && about.iter().any(|l| !l.is_empty()) && !es {
            notes.push(sentence(&about.iter().filter(|l| !l.is_empty()).map(|l| menu_words(l)).collect::<Vec<_>>().join(" ")));
        } else if about != about_item(item.var) && about.iter().any(|l| !l.is_empty()) {
            notes.push(warning_es(&about));
            notes.retain(|n| !n.is_empty());
        }
        if !live(item) && item.var != BINDS {
            notes.push(if es { "Se aplica en el próximo arranque." } else { "Takes effect the next time you launch the game." }.to_owned());
        } else if item.var != BINDS {
            notes.push(if es { "Se aplica al momento." } else { "Applies at once." }.to_owned());
        }
        (title, text, options, notes)
    } else {
        let action = m.at.saturating_sub(ITEMS.len());
        let (name, what, _, _) = action_words(action, es);
        // Where the zips are, in full: the file picked (import), the one just made (export),
        // or the folder.
        if (action == EXPORT || action == IMPORT) && let Some(share) = crate::save_share::share() {
            let file = if m.picking || action == IMPORT {
                m.imports.get(m.import_at)
            } else {
                m.imports.first().filter(|_| m.note.starts_with("EXPORTED TO SAVES"))
            };
            let (shown, word) = match file {
                Some(f) => (share.join(f), if es { "Archivo" } else { "File" }),
                None => (share, if es { "Carpeta" } else { "Folder" }),
            };
            notes.push(format!("{word}: {}", shown.display()));
        }
        (name.to_uppercase(), what.to_owned(), Vec::new(), notes)
    }
}

/// A row's control at the right of the list, its middle at `mid`.
#[allow(clippy::too_many_arguments)]
/// Where a click turns from a step back to a step forward, as drawn (0: no step back): the
/// middle between the arrows, or the slider's knob. The mouse reads the same place.
fn draw_control(c: &mut Canvas, geo: Geo, control: Control, value: &str, values: &[String], mid: f32, arrow_right: f32, picked: bool, dim: bool, es: bool, px: u32, label_end: f32) -> f32 {
    // Measured on the game's (03-12), in the 1920 x 1080 the menu is laid out in.
    let ink = if picked { INK } else if dim { DIM } else { WHITE };
    let chevron_h = geo.s(17.0);
    match control {
        Control::Switch(on) => {
            // The word, then the switch at the right.
            let (x, wd, ht) = (geo.x(875.0), geo.s(61.0), geo.s(28.0));
            {
                let mut p = Paint::of(c);
                let track = if on { if dim { mix_rgb(PINK, DIM, 0.5) } else { PINK } } else if picked { (0xB9, 0xA6, 0xBE) } else { (0x8F, 0x7B, 0x96) };
                p.capsule(x, mid - ht / 2.0, wd, ht, track, true);
                let r = ht / 2.0 - geo.s(3.0);
                let cx = if on { x + wd - ht / 2.0 } else { x + ht / 2.0 };
                p.disc(cx, mid, r, IVORY, 1.0, true);
            }
            let word = match (on, es) {
                (true, true) => "Sí",
                (true, false) => "Yes",
                (false, _) => "No",
            };
            text_mid_right(c, geo.x(855.0), mid, word, BODY_FACE, px, 400, ink);
            0.0
        }
        Control::Slider(at) => {
            // A short value in the middle of its column (x 906); a longer one ends at the row's
            // end and the bar ends before it.
            let tw = width_of(c, value, BODY_FACE, px, 400);
            let short = tw <= geo.s(84.0);
            let (x0, x1) = (geo.x(670.0), if short { geo.x(851.0) } else { geo.x(851.0).min(geo.x(952.0) - tw - geo.s(20.0)) });
            // As the game's own sliders: a flat bar with a thin border, pink up to the knob, the
            // knob a small upright pink block with the same border, a little taller than the bar.
            let ht = geo.s(12.0);
            let line = geo.s(1.2).max(1.0);
            // Colours read off the game's slider (03-12): a dark border (#20202C), the empty part
            // the row's own colour lightened.
            let edge = (0x20, 0x20, 0x2C);
            let filled = x0 + (x1 - x0) * at.clamp(0.0, 1.0);
            {
                let mut p = Paint::of(c);
                let (top, bottom) = (mid - ht / 2.0, mid + ht / 2.0);
                // Solid greys read off the game's (a see-through white came out white in the game,
                // the menu being see-through itself): grey-violet, lighter on the row picked.
                let rest = if picked { (0xCF, 0xC3, 0xD0) } else { (0x8E, 0x7B, 0x95) };
                p.rect(x0, top, x1, bottom, rest, 1.0, true);
                if filled > x0 {
                    p.rect(x0, top, filled, bottom, PINK, 1.0, true);
                }
                p.outline(x0, top, x1, bottom, line, edge, 1.0);
                let (kw, kh) = (geo.s(6.0), geo.s(22.0));
                let (k0, k1) = ((filled - kw / 2.0).max(x0 - kw / 2.0), (filled + kw / 2.0).min(x1 + kw / 2.0));
                p.rect(k0, mid - kh / 2.0, k1, mid + kh / 2.0, PINK, 1.0, true);
                p.outline(k0, mid - kh / 2.0, k1, mid + kh / 2.0, line, edge, 1.0);
            }
            if short {
                text_mid(c, geo.x(906.0) - tw / 2.0, mid, value, BODY_FACE, px, 400, ink);
            } else {
                text_mid_right(c, geo.x(952.0), mid, value, BODY_FACE, px, 400, ink);
            }
            filled
        }
        Control::Choice => {
            // As the game's: the value, its place in the list ("1 / 4"), then both arrows at the right.
            let left = geo.x(arrow_right - 36.0);
            let right = geo.x(arrow_right);
            let at = values.iter().position(|v| v == value);
            let mut end = geo.x(855.0);
            if let (Some(i), true) = (at, values.len() > 1) {
                let count = format!("{}  /  {}", i + 1, values.len());
                text_mid_right(c, end, mid, &count, BODY_FACE, px, 400, ink);
                end -= width_of(c, &count, BODY_FACE, px, 400) + geo.s(26.0);
            }
            // The value takes the room the label leaves (at least the old 330).
            let room = (end - label_end - geo.s(40.0)).max(geo.s(330.0));
            let shown = c.fitted(value, Face::named(BODY_FACE, px, 400), room as i32).to_owned();
            text_mid_right(c, end, mid, &shown, BODY_FACE, px, 400, ink);
            // One value only (a PC with one card: Auto): nothing to step to, no arrows.
            if values.len() > 1 {
                let mut p = Paint::of(c);
                p.chevron(left, mid, chevron_h, false, ink);
                p.chevron(right, mid, chevron_h, true, ink);
                (left + right) / 2.0
            } else {
                0.0
            }
        }
        Control::Open => {
            let mut p = Paint::of(c);
            p.chevron(geo.x(arrow_right), mid, chevron_h, true, ink);
            0.0
        }
    }
}
/// A button's word and its key at the foot, ending at `right`. Where it begins.
#[allow(clippy::too_many_arguments)]
fn foot_button(c: &mut Canvas, geo: Geo, right: f32, mid: f32, word: &str, key: char, pad: bool, dualsense: bool, px: u32, fill: f32) -> f32 {
    let r = geo.key(17.0);
    let gap = geo.key(14.0);
    let key_w;
    if key == 'T' {
        // The shoulder buttons on a pad (L1/R1 on a DualSense), Q / E on a keyboard.
        let k = match (pad, dualsense) {
            (true, true) => "L1 / R1",
            (true, false) => "LB / RB",
            (false, _) => "Q / E",
        };
        let kw = width_of(c, k, HEAD_FACE, geo.px(19.0), 400);
        key_w = kw + geo.s(22.0);
        {
            let mut p = Paint::of(c);
            p.outline(right - key_w, mid - r, right, mid + r, geo.s(2.0).max(1.0), WHITE, 1.0);
        }
        text_mid(c, right - key_w + geo.s(11.0), mid, k, HEAD_FACE, geo.px(19.0), 400, WHITE);
    } else if pad {
        key_w = 2.0 * r;
        let cx = right - r;
        {
            let mut p = Paint::of(c);
            p.ring(cx, mid, r - geo.s(1.0), geo.s(2.2), WHITE);
            if dualsense {
                let s = r * 0.42;
                if key == 'A' {
                    p.line((cx - s, mid - s), (cx + s, mid + s), geo.s(2.2), WHITE, true);
                    p.line((cx - s, mid + s), (cx + s, mid - s), geo.s(2.2), WHITE, true);
                } else if key == 'X' {
                    // Square.
                    p.outline(cx - s, mid - s, cx + s, mid + s, geo.s(2.2), WHITE, 1.0);
                } else if key == 'Y' {
                    // Triangle.
                    let (a, b, d) = ((cx, mid - s), (cx - s, mid + s * 0.8), (cx + s, mid + s * 0.8));
                    p.line(a, b, geo.s(2.2), WHITE, true);
                    p.line(b, d, geo.s(2.2), WHITE, true);
                    p.line(d, a, geo.s(2.2), WHITE, true);
                } else {
                    p.ring(cx, mid, s, geo.s(2.2), WHITE);
                }
            }
        }
        if !dualsense {
            let k = key.to_string();
            let kw = width_of(c, &k, HEAD_FACE, geo.px(22.0), 400);
            text_mid(c, cx - kw / 2.0, mid, &k, HEAD_FACE, geo.px(22.0), 400, WHITE);
        }
    } else {
        let k = match key {
            'A' => "ENTER",
            'X' => "SPACE",
            'Y' => "F",
            _ => "ESC",
        };
        let kw = width_of(c, k, HEAD_FACE, geo.px(19.0), 400);
        key_w = kw + geo.s(22.0);
        {
            let mut p = Paint::of(c);
            p.outline(right - key_w, mid - r, right, mid + r, geo.s(2.0).max(1.0), WHITE, 1.0);
        }
        text_mid(c, right - key_w + geo.s(11.0), mid, k, HEAD_FACE, geo.px(19.0), 400, WHITE);
    }
    // Held: a ring round the key fills clockwise from the top.
    if fill > 0.0 {
        let (cx, rr) = (right - key_w / 2.0, (key_w / 2.0).max(r) + geo.s(5.0));
        let steps = 48;
        let shown = ((steps as f32) * fill).ceil() as usize;
        let mut p = Paint::of(c);
        let at = |k: usize| {
            let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * k as f32 / steps as f32;
            (cx + rr * a.cos(), mid + rr * a.sin())
        };
        for k in 0..shown.min(steps) {
            p.line(at(k), at(k + 1), geo.s(3.0), PINK, true);
        }
    }
    let ww = width_of(c, word, HEAD_FACE, px, 400);
    let x = right - key_w - gap - ww;
    text_mid(c, x, mid, word, HEAD_FACE, px, 400, WHITE);
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_is_in_one_tab() {
        let mut seen: Vec<&str> = Vec::new();
        for tab in TABS {
            for s in tab.sections {
                for e in s.rows {
                    if let Entry::Var(v) = e {
                        assert!(ITEMS.iter().any(|i| i.var == *v), "{v} is not a setting");
                        assert!(!seen.contains(v), "{v} is in two places");
                        seen.push(v);
                    }
                }
            }
        }
        for item in ITEMS {
            if item.var != PAGE {
                assert!(seen.contains(&item.var), "{} is in no tab", item.var);
            }
        }
    }

    #[test]
    fn every_setting_has_a_name_and_help_in_both_languages() {
        for item in ITEMS.iter().filter(|i| i.var != PAGE) {
            assert!(!label(item.var, false).is_empty(), "{} has no English name", item.var);
            assert!(!label(item.var, true).is_empty(), "{} has no Spanish name", item.var);
            assert!(!help_es(item.var).is_empty(), "{} has no Spanish help", item.var);
            assert!(!help_en(item.var).is_empty(), "{} has no English help", item.var);
        }
    }

    #[test]
    fn capitals_read_as_a_sentence() {
        assert_eq!(sentence("NEEDS AN RTX CARD. OFF: THE PICTURE AS IT IS."), "Needs an RTX card. Off: the picture as it is.");
        assert_eq!(sentence("2X SHOWS TWICE THE FRAMES ON SERIES X"), "2× shows twice the frames on Series X");
    }

    #[test]
    fn values_read_as_words() {
        assert_eq!(value_text(X_RES, "2560X1440", false), "2560 × 1440");
        assert_eq!(value_text(FRAMEGEN, "3X", false), "×3");
        assert_eq!(value_text("DARNER_AMBIENT", "0.8", true), "0,8");
        assert_eq!(value_text("DARNER_SHADOW_LIFT", "40%", true), "40 %");
        assert_eq!(value_text("DARNER_MENU_FPS", "NONE", true), "Sin límite");
    }

    #[test]
    fn the_packed_picture_is_solid_where_text_was_drawn() {
        let mut out = [0u8; 8];
        pack_row(&[10, 20, 30, 0, 40, 50, 60, 128], &mut out);
        assert_eq!(out, [30, 20, 10, 255, 60, 50, 40, 128]);
    }

    /// Pictures of every tab in the menu's own colours, in
    /// `DARNER_MENU_SHOT` as .ppm files.
    #[test]
    #[ignore = "writes pictures; run with DARNER_MENU_SHOT"]
    fn look_pictures() {
        let Some(dir) = std::env::var_os("DARNER_MENU_SHOT") else { return };
        let dir = std::path::Path::new(&dir);
        let width = std::env::var("DARNER_MENU_SHOT_WIDTH").ok().and_then(|v| v.parse().ok()).unwrap_or(1920u32);
        let height = std::env::var("DARNER_MENU_SHOT_HEIGHT").ok().and_then(|v| v.parse().ok()).unwrap_or(1080u32);
        let shot = |name: &str, m: &Menu| {
            let mut cache = None;
            let (canvas, _, _) = render(m, (width, height), 0.0, &mut cache).expect("a picture");
            let px = canvas.bgra();
            let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
            for y in 0..height as usize {
                for x in 0..width as usize {
                    let i = (y * width as usize + x) * 4;
                    // The menu's own colours, nothing behind it.
                    ppm.extend_from_slice(&[px[i + 2], px[i + 1], px[i]]);
                }
            }
            std::fs::write(dir.join(format!("{name}.ppm")), ppm).unwrap();
        };
        for es in [false, true] {
            let mut m = blank();
            let lang = if es { "es" } else { "en" };
            // Set, not the system's: the pictures do not follow the PC they are made on.
            let row = ITEMS.iter().position(|i| i.var == LANGUAGE).unwrap();
            lang.clone_into(&mut m.values[row]);
            // As saved and started with: no change waiting for a restart.
            m.started = m.values.clone();
            m.launched = m.values.clone();
            for tab in 0..TABS.len() {
                m.look.as_mut().unwrap().tab = tab;
                let rows = m.look_rows(tab);
                m.at = rows[rows.len().min(3) - 1];
                shot(&format!("look-{lang}-{tab}"), &m);
            }
            m.look.as_mut().unwrap().tab = 5;
            m.at = ITEMS.len() + CLEAR;
            m.look.as_mut().unwrap().confirm = Some((CLEAR, false));
            shot(&format!("look-{lang}-confirm"), &m);
            m.look.as_mut().unwrap().confirm = None;
            m.look.as_mut().unwrap().pad = true;
            m.look.as_mut().unwrap().tab = 3;
            let panel = ITEMS.iter().position(|i| i.var == "DARNER_PANEL").unwrap();
            "1".clone_into(&mut m.values[panel]);
            m.at = ITEMS.iter().position(|i| i.var == "DARNER_PANEL_GRAPHS").unwrap();
            shot(&format!("look-{lang}-hud-pad"), &m);
        }
    }

    /// Tests only, a check by eye: the game's own DISPLAY page written out in the menu's places
    /// (`look-simulacro.ppm` in `DARNER_MENU_SHOT`), to lay over a capture of it.
    #[test]
    #[ignore = "writes a picture; run with DARNER_MENU_SHOT"]
    fn look_mock_of_the_games_page() {
        let Some(dir) = std::env::var_os("DARNER_MENU_SHOT") else { return };
        let mut m = blank();
        let lang = ITEMS.iter().position(|i| i.var == LANGUAGE).unwrap();
        "es".clone_into(&mut m.values[lang]);
        let slider = |row: usize, label: &str, at: f32, value: &str| Placed::Row {
            row,
            label: label.to_owned(),
            value: value.to_owned(),
            control: Control::Slider(at),
            values: Vec::new(),
            dim: false,
            pending: false,
        };
        let line = |index: usize, label: &str| Placed::Line { index, label: label.to_owned(), value: String::new(), strong: false };
        let placed = vec![
            Placed::Heading("PANTALLA".to_owned()),
            line(9000, "Calibrar brillo"),
            line(9001, "Zona segura"),
            Placed::Heading("EFECTOS VISUALES".to_owned()),
            slider(9002, "Intensidad de los efectos de estado del jugador", 1.0, "5"),
            slider(9003, "Intensidad de los efectos de impacto", 1.0, "5"),
            slider(9004, "Intensidad de los efectos de amenaza", 1.0, "5"),
            slider(9005, "Intensidad del desenfoque de movimiento", 0.3, "3"),
            Placed::Row { row: 9006, label: "Desmembramientos".to_owned(), value: "Sí".to_owned(), control: Control::Switch(true), values: Vec::new(), dim: false, pending: false },
        ];
        MOCK.with(|k| {
            *k.borrow_mut() = Some(Mock {
                title: "AJUSTES",
                tabs: vec!["ESQUEMA DE CONTROLES", "MANDO", "JUGABILIDAD", "PANTALLA", "INTERFAZ DE USUARIO", "CÁMARA", "AUDIO"],
                tab: 3,
                placed,
                picked: 9001,
                help: ("ZONA SEGURA".to_owned(), "Ajusta la zona segura para que se adapte a tu pantalla.".to_owned()),
            });
        });
        let (width, height) = (1920u32, 1080u32);
        let mut cache = None;
        let (canvas, _, _) = render(&m, (width, height), 0.0, &mut cache).expect("a picture");
        let px = canvas.bgra();
        let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
        for i in 0..(width * height) as usize {
            ppm.extend_from_slice(&[px[i * 4 + 2], px[i * 4 + 1], px[i * 4]]);
        }
        std::fs::write(std::path::Path::new(&dir).join("look-simulacro.ppm"), ppm).unwrap();
    }

    #[test]
    fn a_click_on_a_drawn_arrow_steps_its_way() {
        // At several sizes: the left arrow steps back and the right one forward, where they are
        // drawn (a short value such as the language put the left arrow past a fixed split).
        for size in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
            for var in [LANGUAGE, SEE, "DARNER_MENU_FPS"] {
                let mut m = blank();
                m.at = ITEMS.iter().position(|i| i.var == var).unwrap();
                let mut cache = None;
                let (_, hits, _) = render(&m, size, 0.0, &mut cache).expect("a picture");
                m.look.as_mut().unwrap().hits = hits;
                let left = m.look_click_at(m.at, false).expect("a left arrow");
                let right = m.look_click_at(m.at, true).expect("a right arrow");
                assert!(left.0 < right.0, "{var} at {size:?}: {left:?} {right:?}");
                assert_eq!(m.look_box_hit(left).map(|h| (h.row, h.step)), Some((m.at, -1)), "{var} at {size:?}: left");
                assert_eq!(m.look_box_hit(right).map(|h| (h.row, h.step)), Some((m.at, 1)), "{var} at {size:?}: right");
            }
        }
    }

    fn blank() -> Menu {
        let mut m = super::super::tests::blank_menu();
        m.look = Some(Box::new(State::new()));
        // As a start without the row set: the default see-through.
        let see = ITEMS.iter().position(|i| i.var == SEE).unwrap();
        m.values[see].clear();
        m
    }
}
