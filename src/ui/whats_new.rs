//! «Novedades»: lo nuevo de cada versión.
//!
//! Se abre sola la primera vez que arranca una versión nueva sobre una
//! configuración anterior (`UiSettings::seen_version`), no en una instalación
//! nueva, y siempre desde Ajustes. Muestra las versiones que el usuario aún no
//! había visto, de la más nueva a la más antigua.

use super::AppIcon;
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

/// En qué apartado va una novedad (en este orden).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    /// Funciones nuevas.
    New,
    /// Lo que ya había, mejor.
    Improved,
    /// Arreglos.
    Fixed,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::New, Kind::Improved, Kind::Fixed];

    fn heading(self) -> &'static str {
        match self {
            Kind::New => tr("Funciones nuevas", "New features"),
            Kind::Improved => tr("Ajustes", "Improvements"),
            Kind::Fixed => tr("Arreglos", "Fixes"),
        }
    }
}

/// Una novedad: apartado, icono, título y explicación (español, inglés).
struct Item {
    kind: Kind,
    icon: fn() -> Icon,
    title: [&'static str; 2],
    detail: [String; 2],
}

struct Release {
    version: &'static str,
    items: fn() -> Vec<Item>,
}

/// Las versiones con novedades, de la más nueva a la más antigua.
const RELEASES: &[Release] = &[
    Release { version: "0.9.2", items: release_0_9_2 },
    Release { version: "0.9.1", items: release_0_9_1 },
    Release { version: "0.9.0", items: release_0_9_0 },
    Release { version: "0.8.9", items: release_0_8_9 },
    Release { version: "0.8.8", items: release_0_8_8 },
    Release { version: "0.8.7", items: release_0_8_7 },
    Release { version: "0.8.6", items: release_0_8_6 },
    Release { version: "0.8.5", items: release_0_8_5 },
    Release { version: "0.8.4", items: release_0_8_4 },
    Release { version: "0.8.3", items: release_0_8_3 },
    Release { version: "0.8.2", items: release_0_8_2 },
    Release { version: "0.8.1", items: release_0_8_1 },
    Release { version: "0.8.0", items: release_0_8_0 },
    Release { version: "0.7.0", items: release_0_7_0 },
    Release { version: "0.6.0", items: release_0_6_0 },
    Release { version: "0.5.0", items: release_0_5_0 },
    Release { version: "0.4.0", items: release_0_4_0 },
];

fn release_0_9_2() -> Vec<Item> {
    vec![Item {
        kind: Kind::Improved,
        icon: || AppIcon::Monitor.icon(),
        title: ["Prioridad a los 60 fps en juegos", "Prioritizing 60 fps for games"],
        detail: [
            "El asistente da más peso a una medición nueva cuando la subida se mantiene estable. Si no alcanza para 720p60, puede elegir 540p60 antes de bajar a 30 fps. Los atascos recientes siguen limitando la calidad inicial.".into(),
            "The assistant gives a new upload test more weight when the connection holds steady. When 720p60 is out of reach, it can choose 540p60 before dropping to 30 fps. Recent congestion still limits the starting quality.".into(),
        ],
    }]
}

fn release_0_9_1() -> Vec<Item> {
    vec![Item {
        kind: Kind::Improved,
        icon: || AppIcon::Radio.icon(),
        title: ["Recuperación del bitrate durante el directo", "Bitrate recovery while streaming"],
        detail: [
            "Si la conexión vuelve a fallar al subir la calidad, Streamlet puede recuperarla antes en pasos pequeños. Comprueba que todos los destinos reciban vídeo de forma continua y espera más si se repiten los atascos.".into(),
            "If the connection struggles again as quality increases, Streamlet can restore it sooner in small steps. It checks that video is flowing steadily to every destination and waits longer if congestion keeps returning.".into(),
        ],
    }]
}

fn release_0_9_0() -> Vec<Item> {
    let mut items = vec![
        Item {
            kind: Kind::Improved,
            icon: || AppIcon::Monitor.icon(),
            title: ["Asistente de calidad automática", "Automatic quality assistant"],
            detail: [
                "Elige juego, pantalla o charla y los destinos. Verás la calidad de inicio y el bitrate durante el directo. Una conexión lenta ya no reduce permanentemente el lienzo al aplicar el asistente en modo automático.".into(),
                "Choose gaming, screen or talk and your destinations. See the starting quality and live bitrate. A slow connection no longer permanently shrinks your canvas when applying automatic settings.".into(),
            ],
        },
        Item {
            kind: Kind::Fixed,
            icon: || AppIcon::Radio.icon(),
            title: ["Recuperación entre directos", "Recovery between streams"],
            detail: [
                "Los reinicios seguidos comparten la misma protección ante una caída de subida. Tras varios minutos estables, Streamlet puede probar más calidad en el siguiente directo. El bitrate dinámico espera a que se despejen todas las salidas antes de subir.".into(),
                "Quick restarts share the same protection against upload drops. After several stable minutes, Streamlet can try higher quality next time. Dynamic bitrate waits for all outputs to clear before increasing.".into(),
            ],
        },
    ];
    if cfg!(windows) {
        items.push(Item {
            kind: Kind::Improved,
            icon: || AppIcon::Radio.icon(),
            title: ["Envío en Windows", "Streaming on Windows"],
            detail: [
                "Streamlet usa la demora del envío y las señales de red de Windows para detectar congestión. Al volver a conectar en modo automático, prioriza las direcciones recientes más fiables del mismo servidor.".into(),
                "Streamlet uses send delay and Windows network signals to detect congestion. When reconnecting automatically, it favors recently reliable addresses for the same server.".into(),
            ],
        });
    }
    items
}

fn release_0_8_9() -> Vec<Item> {
    let mut items = vec![Item {
        kind: Kind::Improved,
        icon: || AppIcon::Radio.icon(),
        title: ["Recuperación del bitrate", "Bitrate recovery"],
        detail: [
            "El bitrate adaptativo recupera la calidad antes cuando se vacía la cola y la conexión vuelve a sostener el envío.".into(),
            "Adaptive bitrate restores quality sooner when the queue drains and the connection can sustain delivery again.".into(),
        ],
    }];
    if cfg!(windows) {
        items.push(Item {
            kind: Kind::Fixed,
            icon: || AppIcon::Monitor.icon(),
            title: ["Recuperación de la captura de ventanas", "Window capture recovery"],
            detail: [
                "La captura nativa tolera pausas breves y cambios transitorios de tamaño. Al seleccionar una ventana nueva tras pasar al respaldo, Streamlet vuelve a intentar la ruta directa.".into(),
                "Native capture tolerates brief pauses and transient size changes. Selecting a new window after a fallback lets Streamlet try the direct path again.".into(),
            ],
        });
    }
    items
}

fn release_0_8_8() -> Vec<Item> {
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    let mut items = Vec::new();
    if cfg!(windows) {
        items.push(item(
            Kind::Improved,
            || AppIcon::Monitor.icon(),
            ["Captura directa y ahorro de GPU", "Direct capture and GPU savings"],
            "Las escenas compatibles con una sola ventana pueden enviar el vídeo directamente a NVENC. Streamlet reduce el trabajo de la vista previa en segundo plano bajo presión de GPU y mantiene el ritmo configurado de la salida.",
            "Supported single-window scenes can send video directly to NVENC. Streamlet reduces background preview work under GPU pressure while keeping the configured output rate.",
        ));
    }
    items.push(item(
        Kind::Improved,
        || AppIcon::Radio.icon(),
        ["Medición de subida en el asistente", "Upload measurement in the setup wizard"],
        "El asistente permite medir la subida antes de conectar un destino y usa la medición para recomendar los ajustes de emisión.",
        "The setup wizard can measure upload before you connect a destination and uses the result to recommend streaming settings.",
    ));
    items
}

fn release_0_8_7() -> Vec<Item> {
    use Kind::Fixed;
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    let mut items = Vec::new();
    if cfg!(windows) {
        items.push(item(
            Fixed,
            || AppIcon::Volume.icon(),
            ["Audio de aplicaciones más estable", "More reliable application audio"],
            "La captura de audio de aplicaciones vuelve a intentar abrir WASAPI cuando Windows la rechaza. Si llega sonido pero el mezclador deja de reproducirlo, reancla esa entrada. Los canales silenciados dejan de abrir capturas innecesarias.",
            "Application audio capture retries when Windows rejects WASAPI. If audio arrives but the mixer stops playing it, that input is reanchored. Muted channels no longer open unnecessary captures.",
        ));
    }
    items
}

fn release_0_8_6() -> Vec<Item> {
    use Kind::Fixed;
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    vec![item(
        Fixed,
        || AppIcon::Monitor.icon(),
        ["Cambios de escena con la ventana oculta", "Scene changes with the window hidden"],
        "Si cambiabas de escena con la ventana oculta y sin emitir ni grabar, las capturas de la escena anterior seguían abiertas hasta volver a ver Streamlet. Ahora se cierran al terminar el cambio.",
        "If you changed scenes with the window hidden and without streaming or recording, the captures of the previous scene stayed open until you saw Streamlet again. Now they close when the change ends.",
    )]
}

fn release_0_8_5() -> Vec<Item> {
    use Kind::Fixed;
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    vec![
        item(
            Fixed,
            || AppIcon::Radio.icon(),
            ["Menos tiempo con la calidad por los suelos", "Less time at very low quality"],
            "Con el bitrate dinámico, cuando la conexión se atasca la calidad baja a lo que de verdad da la subida, no a la mitad, y empieza a volver a los 10 segundos aunque se haya atascado varias veces.",
            "With dynamic bitrate, when the connection jams quality drops to what the upload really gives, not to half of it, and it starts coming back after 10 seconds even after several jams.",
        ),
        item(
            Fixed,
            || AppIcon::Monitor.icon(),
            ["Una parada del PC no baja la calidad", "A PC freeze no longer lowers quality"],
            "Si el ordenador se queda parado un momento, las imágenes atrasadas salen de golpe y parecía un fallo de la conexión. Ahora sólo se baja la calidad si se pierden imágenes o si el atasco sigue.",
            "If the computer freezes for a moment, the late frames go out all at once, which looked like a connection problem. Now quality only drops if frames are lost or the jam continues.",
        ),
    ]
}

fn release_0_8_4() -> Vec<Item> {
    use Kind::Fixed;
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    vec![item(
        Fixed,
        || AppIcon::Radio.icon(),
        ["La calidad vuelve antes tras un arranque lento", "Quality comes back sooner after a slow start"],
        "Con el bitrate dinámico, si la conexión tardaba unos segundos en coger ritmo al empezar el directo, la calidad podía tardar más de un minuto en recuperarse. Ahora vuelve en cuanto se pone al día, si no se ha perdido ninguna imagen.",
        "With dynamic bitrate, if the connection took a few seconds to get up to speed when going live, quality could take over a minute to recover. Now it comes back as soon as it catches up, as long as no frames were dropped.",
    )]
}

fn release_0_8_3() -> Vec<Item> {
    use Kind::Fixed;
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    let mut items = Vec::new();
    if !cfg!(target_os = "macos") {
        items.push(item(
            Fixed,
            || AppIcon::Radio.icon(),
            ["Twitch Enhanced Broadcasting en Windows y Linux", "Twitch Enhanced Broadcasting on Windows and Linux"],
            "Twitch indica con qué codificador emitir y Streamlet no entendía sus nombres fuera de macOS, así que se quedaba en la calidad de respaldo. Ahora los entiende y emite con la tarjeta gráfica que codifica (NVENC si la tienes).",
            "Twitch says which encoder to stream with and Streamlet didn't understand its names outside macOS, so it stayed in fallback quality. Now it does, and it streams with the graphics card that encodes (NVENC if you have it).",
        ));
    }
    items
}

fn release_0_8_2() -> Vec<Item> {
    use Kind::Fixed;
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    let mut items = Vec::new();
    if !cfg!(target_os = "macos") {
        items.push(item(
            Fixed,
            || AppIcon::Radio.icon(),
            ["Twitch Enhanced Broadcasting, completo", "Twitch Enhanced Broadcasting, complete"],
            "Además del modelo de la tarjeta gráfica, Twitch pedía la versión de su driver y seguía en la calidad de respaldo. Ahora se la enviamos.",
            "Besides the graphics card model, Twitch asked for its driver version and stayed in fallback quality. Now we send it.",
        ));
    }
    items
}

fn release_0_8_1() -> Vec<Item> {
    use Kind::Fixed;
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    let mut items = Vec::new();
    if !cfg!(target_os = "macos") {
        items.push(item(
            Fixed,
            || AppIcon::Monitor.icon(),
            ["La ventana se ve nada más abrir", "The window shows up right away"],
            "Al abrir la app, la ventana podía quedarse transparente varios segundos mientras se preparaban los micrófonos. Ahora aparece al instante y abajo dice «Preparando audio, vídeo y codificadores…» hasta que todo está listo.",
            "When opening the app, the window could stay transparent for several seconds while the microphones got ready. Now it shows up right away and the bottom bar says “Getting audio, video and encoders ready…” until everything is set.",
        ));
        items.push(item(
            Fixed,
            || AppIcon::Radio.icon(),
            ["Twitch en calidad mejorada", "Twitch in enhanced quality"],
            "Twitch rechazaba los datos de la tarjeta gráfica y el directo se quedaba en amarillo, en la calidad de respaldo. Ahora se envían bien y Enhanced Broadcasting puede activarse.",
            "Twitch rejected the graphics card details and the stream stayed yellow, in fallback quality. Now they're sent correctly and Enhanced Broadcasting can turn on.",
        ));
    }
    if cfg!(windows) {
        items.push(item(
            Fixed,
            || super::twitch::lucide("refresh-cw"),
            ["El aviso de actualización se cierra al pulsarlo", "The update notice closes when you click it"],
            "Al pulsar «Actualizar» o «Reiniciar y actualizar», el aviso se quedaba en pantalla.",
            "After clicking “Update” or “Restart and update”, the notice stayed on screen.",
        ));
    }
    items
}

fn release_0_8_0() -> Vec<Item> {
    use Kind::{Fixed, Improved, New};
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    let mut items = Vec::new();
    if cfg!(windows) {
        items.push(item(
            New,
            || super::twitch::lucide("refresh-cw"),
            ["Actualizaciones desde la app", "Updates from the app"],
            "Cuando sale una versión nueva, Streamlet te avisa con «Actualizar»: la descarga, comprueba que es la publicada y, con «Reiniciar y actualizar», se instala sola y se vuelve a abrir. Nunca en directo ni grabando. El instalador también sabe si ya la tienes y dice «Actualizar».",
            "When a new version is out, Streamlet tells you with “Update”: it downloads it, checks it's the published one and, with “Restart and update”, installs itself and reopens. Never while streaming or recording. The installer also knows if you already have it and says “Update”.",
        ));
        items.push(item(
            Fixed,
            || AppIcon::Volume.icon(),
            ["Sin chasquidos en el audio del PC", "No more crackles in your PC audio"],
            "En portátiles con dos gráficas, el audio de los auriculares podía chasquear mientras Streamlet estaba abierto. Ahora la imagen se compone en la gráfica que dibuja tu pantalla y Streamlet no toca la latencia del audio del sistema.",
            "On laptops with two graphics cards, headphone audio could crackle while Streamlet was open. Now the image is composed on the graphics card that drives your screen and Streamlet leaves the system audio latency alone.",
        ));
        items.push(item(
            Improved,
            || AppIcon::Monitor.icon(),
            ["La mitad de procesador", "Half the CPU"],
            "Componer en la gráfica de la pantalla evita copiar cada imagen entre las dos gráficas: emitiendo, Streamlet gasta más o menos la mitad de procesador que antes.",
            "Composing on the screen's graphics card avoids copying every frame between the two cards: while streaming, Streamlet uses about half the CPU it used before.",
        ));
        items.push(item(
            Fixed,
            || AppIcon::Monitor.icon(),
            ["La ventana se arrastra y se cierra desde arriba", "Drag and close the window from the top"],
            "A veces la barra de título dejaba de responder: no se podía mover la ventana a otra pantalla ni cerrarla con la X.",
            "Sometimes the title bar stopped responding: you couldn't move the window to another screen or close it with the X.",
        ));
        items.push(item(
            Fixed,
            || AppIcon::Radio.icon(),
            ["El codificador de la gráfica, más fiable", "A more reliable graphics card encoder"],
            "Si NVENC falla, el directo pasa a AMD AMF antes que al procesador, y abrir el micrófono ya no congela la ventana al arrancar.",
            "If NVENC fails, the stream switches to AMD AMF before the CPU, and opening the microphone no longer freezes the window at startup.",
        ));
    }
    items.push(item(
        Fixed,
        || AppIcon::Monitor.icon(),
        ["Un driver atascado ya no bloquea el arranque", "A stuck driver no longer blocks startup"],
        "Al arrancar, Streamlet prueba qué codificadores de vídeo funcionan. Si el driver de la gráfica no contesta, a los 15 s se da ese codificador por no disponible y se sigue con los demás.",
        "At startup, Streamlet tests which video encoders work. If the graphics driver doesn't answer, after 15 s that encoder counts as unavailable and the rest carry on.",
    ));
    items
}

fn release_0_7_0() -> Vec<Item> {
    use Kind::{Fixed, Improved, New};
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    let mut items = Vec::new();
    if !cfg!(target_os = "macos") {
        items.extend([
            item(
                New,
                || super::twitch::lucide("globe"),
                ["Páginas web como fuente", "Web pages as a source"],
                "Alertas, metas o cualquier página, con fondo transparente, el tamaño y los fps que elijas y tu propio CSS. Se usa el Google Chrome, Chromium, Brave o Microsoft Edge que tengas instalado (en Windows, Edge ya viene). Una página quieta no gasta nada; si una alerta animada va pesada en un equipo modesto, bájala a 15 fps.",
                "Alerts, goals or any page, with a transparent background, the size and fps you pick and your own CSS. It uses the Google Chrome, Chromium, Brave or Microsoft Edge you have installed (Windows already comes with Edge). A still page costs nothing; if an animated alert is heavy on a modest computer, lower it to 15 fps.",
            ),
            item(
                New,
                || AppIcon::Camera.icon(),
                ["Quitar el fondo de la cámara", "Remove the camera background"],
                "Sin croma: en las propiedades de la cámara, «Quitar el fondo» deja sólo a la persona. Se calcula en el procesador; con «Recorte rápido» gasta la mitad.",
                "No green screen: in the camera's properties, “Remove background” leaves only the person. It runs on the processor; “Fast cutout” uses half as much.",
            ),
        ]);
    }
    items.push(item(
        New,
        || AppIcon::Radio.icon(),
        ["Calidad automática", "Automatic quality"],
        "Si tu subida no da para la calidad elegida con todos tus destinos, el directo sale con la resolución, los fps y el bitrate que caben, sin pasar del máximo de cada plataforma. La subida se aprende en cada directo (o con el asistente) y, si a mitad de directo no da, el chat te lo dice. En Ajustes → Salida → Red se ve la subida guardada y se desactiva.",
        "If your upload can't carry the chosen quality to all your destinations, the stream goes out with the resolution, fps and bitrate that fit, never above each platform's maximum. The upload is learned in each stream (or with the assistant) and, if it falls short mid-stream, the chat tells you. Settings → Output → Network shows the saved upload and turns it off.",
    ));
    items.push(item(
        New,
        || AppIcon::SlidersHorizontal.icon(),
        ["Modos Juego, Trabajo y Charla", "Gaming, Work and Talk modes"],
        "En Ajustes → Salida → Red eliges el modo. Si la subida no da para todo, en Juego se mantienen los 60 fps y en Trabajo o Charla la resolución a 30 fps, para que el texto y las caras se vean nítidos. En Juego, mientras juegas con Streamlet en segundo plano, la vista previa baja a 15 fps y deja la gráfica al juego.",
        "In Settings → Output → Network you pick the mode. If the upload can't carry everything, Gaming keeps 60 fps and Work or Talk keep the resolution at 30 fps, so text and faces stay sharp. In Gaming, while you play with Streamlet in the background, the preview drops to 15 fps and leaves the graphics card to the game.",
    ));
    items.push(item(
        New,
        || AppIcon::Volume.icon(),
        ["Un Chrome para el directo, con su propio canal", "A Chrome for the stream, with its own channel"],
        "Chrome mezcla el sonido de todas sus pestañas. Si abres un segundo Chrome con otra carpeta de perfil (google-chrome --user-data-dir=~/.config/chrome-directo), en el mezclador sale como canal aparte, «Google Chrome (chrome-directo)», y eliges qué va al directo y qué no.",
        "Chrome mixes the sound of all its tabs. If you open a second Chrome with another profile folder (google-chrome --user-data-dir=~/.config/chrome-directo), it shows up in the mixer as its own channel, “Google Chrome (chrome-directo)”, so you choose what goes to the stream.",
    ));
    items.push(item(
        Fixed,
        || AppIcon::Monitor.icon(),
        ["El diálogo para elegir ventana ya no se esconde", "The window picker no longer hides"],
        "Cuando el sistema tenía que preguntar qué pantalla o ventana compartir, su diálogo podía abrirse detrás de Streamlet y la captura se quedaba esperando. Ahora sale siempre delante.",
        "When the system had to ask which screen or window to share, its dialog could open behind Streamlet and the capture kept waiting. Now it always shows up in front.",
    ));
    items.push(item(
        Fixed,
        || AppIcon::Radio.icon(),
        ["Kick ya no te deja fuera del directo sin avisar", "Kick no longer drops your stream silently"],
        "Kick podía dar el directo por terminado mientras seguía aceptando el vídeo, y Streamlet no se enteraba. Ahora comprueba cada minuto que Kick te ve en directo y, si no, reconecta sólo la emisión a Kick. Además, el chat de Kick se reconecta solo si se queda callado más de un minuto.",
        "Kick could end the stream while still accepting the video, and Streamlet never noticed. Now it checks every minute that Kick shows you live and, if not, reconnects just the stream to Kick. The Kick chat also reconnects by itself if it goes quiet for over a minute.",
    ));
    items.push(item(
        New,
        || AppIcon::Volume.icon(),
        ["Cuánto se oye tu directo", "How loud your stream is"],
        "Junto al máster del mezclador ves la sonoridad del directo en LUFS (los últimos 3 s, como los medidores de radio y streaming), en verde si está en la zona habitual de los directos (de −20 a −12) y en amarillo si suena bajo o alto.",
        "Next to the mixer's master you see the stream's loudness in LUFS (the last 3 s, like radio and streaming meters), green when it's in the usual range for streams (−20 to −12) and yellow when it's quiet or loud.",
    ));
    items.push(item(
        Improved,
        || AppIcon::Monitor.icon(),
        ["Menos procesador con la calidad rebajada", "Less CPU when quality is lowered"],
        "Cuando el directo sale a menos resolución que el lienzo, la imagen ya se reduce en la gráfica, con el mismo filtro nítido que las fuentes, en vez de en el procesador.",
        "When the stream goes out below the canvas resolution, the picture is now shrunk on the graphics card, with the same sharp filter as sources, instead of on the CPU.",
    ));
    items.push(item(
        Fixed,
        || AppIcon::Radio.icon(),
        ["Subir o bajar la calidad ya no deja el directo invisible", "Raising or lowering quality no longer hides the stream"],
        "Al cambiar de calidad en directo, Streamlet volvía a conectar antes de que cerrara la conexión anterior y Twitch o Kick se quedaban con la vieja: el directo enviaba pero no se veía. Ahora espera a que cierre (un par de segundos). El botón dice también el bitrate, para que se vea qué cambia.",
        "When changing quality live, Streamlet reconnected before the old connection had closed and Twitch or Kick kept the old one: the stream was sending but couldn't be seen. Now it waits for it to close (a couple of seconds). The button also shows the bitrate, so you can see what changes.",
    ));
    items.push(item(
        Fixed,
        || AppIcon::BadgeCheck.icon(),
        ["Preguntas con el aspecto de la app", "Questions that match the app"],
        "Las confirmaciones (emitir con el micrófono apagado, detener el directo, borrar una escena, salir…) salían en un cuadro blanco en Linux y Windows. Ahora usan los colores de la app, Intro acepta y Escape cancela.",
        "Confirmations (streaming with the mic off, stopping the stream, deleting a scene, quitting…) showed up in a white box on Linux and Windows. Now they use the app's colors, Enter accepts and Escape cancels.",
    ));
    items.push(item(
        Improved,
        || AppIcon::Record.icon(),
        ["Shorts sólo cuando los pides", "Shorts only when you ask"],
        "Guardar lo último en vertical es una segunda codificación a 1080×1920 durante todo el directo. Ahora no arranca hasta que pulsas «Short» la primera vez (desde entonces guarda como siempre); si emites también en vertical, funciona desde el principio.",
        "Keeping the last minutes in vertical is a second 1080×1920 encode for the whole stream. Now it doesn't start until you press «Short» the first time (from then on it saves as usual); if you also stream vertically, it works from the start.",
    ));
    items.push(item(
        Improved,
        || AppIcon::Radio.icon(),
        ["El directo vuelve antes a su calidad", "The stream gets back to its quality sooner"],
        "Al conectar, la subida aún no va a su ritmo y antes se tomaba por la capacidad real: el directo bajaba a lo mínimo y tardaba medio minuto en volver. Ahora los primeros segundos no cuentan así, y tras un atasco sube a saltos cada vez más cortos hasta cerca de donde iba. Además, la composición y el audio piden prioridad alta y el equipo no se suspende mientras emites o grabas.",
        "Right after connecting the upload isn't at full speed yet, and it used to be taken for the real capacity: the stream dropped to the minimum and took half a minute to come back. Now those first seconds don't count that way, and after a jam it climbs in ever smaller jumps to near where it was. Composition and audio also ask for high priority, and the computer won't sleep while you stream or record.",
    ));
    items.push(item(
        Fixed,
        || AppIcon::MessageSquare.icon(),
        ["Siempre ves a qué chat escribes", "You always see which chat you're writing to"],
        "Con un solo chat (por ejemplo, Kick) no aparecía su logo junto al campo y parecía que no estaba. Ahora se ve siempre, y si un chat sólo se puede leer, el aviso dice dónde conectar la cuenta.",
        "With a single chat (Kick, for example) its logo didn't show next to the box, so it looked missing. Now it always shows, and if a chat is read-only, the hint says where to connect the account.",
    ));
    items.push(item(
        New,
        || AppIcon::Radio.icon(),
        ["Subir o bajar la calidad sin parar el directo", "Raise or lower quality without stopping the stream"],
        "Si el directo salió rebajado y la conexión va holgada, Controles ofrece «Subir calidad», un escalón cada vez; si la subida no da para lo que sale, «Bajar calidad». El directo se reconecta solo (se corta 2-3 s) y la grabación sigue.",
        "If the stream went out lowered and the connection has room, Controls offers «Raise quality», one step at a time; if the upload can't carry it, «Lower quality». The stream reconnects by itself (2-3 s gap) and the recording keeps going.",
    ));
    items.push(item(
        Fixed,
        || AppIcon::Radio.icon(),
        ["La subida aprendida ya no se hunde con atascos", "Learned upload no longer sinks after jams"],
        "Unos atascos de segundos podían guardar menos de la mitad de tu subida real y el siguiente directo salía a 480p. Ahora cuenta lo que la conexión llevó sin problemas y un directo baja la cifra como mucho a la mitad.",
        "A few seconds of jams could save less than half your real upload, and the next stream went out at 480p. Now it counts what the connection carried without trouble, and a stream lowers the figure by half at most.",
    ));
    items.push(item(
        Improved,
        || AppIcon::Radio.icon(),
        ["Vuelta rápida tras un atasco", "Quick return after a jam"],
        "Si la red se atasca unos segundos después de un rato estable (otro equipo de casa sube algo), el bitrate dinámico vuelve de un salto cerca de donde iba en cuanto hay calma, en vez de subir poco a poco durante casi un minuto. Si se repite, sube con cuidado como antes.",
        "If the network jams for a few seconds after a steady stretch (another device at home uploads something), dynamic bitrate jumps back near where it was as soon as things calm down, instead of climbing for almost a minute. If it happens again, it climbs carefully as before.",
    ));
    items.push(item(
        Improved,
        || AppIcon::Wrench.icon(),
        ["Medir la subida desde Ajustes", "Measure your upload from Settings"],
        "Ajustes → Salida → Red → Medir: la misma prueba que el asistente, pero sólo guarda la subida que aguantó, sin tocar la resolución ni el bitrate.",
        "Settings → Output → Network → Measure: the same test as the assistant, but it only saves the upload that held, without touching resolution or bitrate.",
    ));
    items.push(item(
        Improved,
        || AppIcon::Radio.icon(),
        ["Directos estables con servidores lejanos", "Steady streams to distant servers"],
        if cfg!(target_os = "linux") {
            "La subida que aprende cada directo ahora es lo que sale de media, no las ráfagas: el siguiente directo elige una calidad que de verdad cabe. Si tu sistema no usa BBR para la red, Ajustes → Salida → Red te dice cómo activarlo: con servidores lejanos aguanta mucho más."
        } else {
            "La subida que aprende cada directo ahora es lo que sale de media, no las ráfagas: el siguiente directo elige una calidad que de verdad cabe."
        },
        if cfg!(target_os = "linux") {
            "The upload each stream learns is now what goes out on average, not the bursts: the next stream picks a quality that really fits. If your system doesn't use BBR for networking, Settings → Output → Network tells you how to turn it on: it holds up much better with distant servers."
        } else {
            "The upload each stream learns is now what goes out on average, not the bursts: the next stream picks a quality that really fits."
        },
    ));
    items.push(item(
        Improved,
        || AppIcon::Monitor.icon(),
        ["Shorts sin trabar equipos modestos", "Shorts that don't bog down modest computers"],
        "Sin gráfica que codifique o en modo equipo modesto, los shorts verticales sólo se preparan si también emites en vertical: así no hay una segunda codificación que corte el directo.",
        "Without a GPU encoder or in modest mode, vertical shorts are only prepared when you also stream vertically: no second encode to stutter the stream.",
    ));
    items.push(item(
        Improved,
        || AppIcon::BadgeCheck.icon(),
        ["Páginas web en la revisión antes de emitir", "Web pages in the check before going live"],
        if cfg!(target_os = "macos") {
            "Si una fuente web no muestra nada, el aviso de antes de emitir te pide que revises la dirección."
        } else {
            "Si una fuente web no muestra nada, el aviso de antes de emitir te pide que revises la dirección y que esté instalado Chrome, Chromium, Brave o Edge."
        },
        if cfg!(target_os = "macos") {
            "If a web source shows nothing, the warning before going live asks you to check the address."
        } else {
            "If a web source shows nothing, the warning before going live asks you to check the address and that Chrome, Chromium, Brave or Edge is installed."
        },
    ));
    if !cfg!(target_os = "macos") {
        items.push(item(
            Fixed,
            || AppIcon::Volume.icon(),
            ["Audio del directo sin gorgoteo", "Stream audio without gurgling"],
            "El audio del sistema, de cada app y de las pestañas del navegador sonaba robótico en el directo y en las grabaciones: se perdía un trozo de cada paquete. Ahora llega entero (sale 50 ms más tarde, sin desincronizarse con la imagen).",
            "System audio, each app's audio and browser tabs sounded robotic in the stream and recordings: part of every packet was lost. Now it arrives whole (50 ms later, still in sync with the picture).",
        ));
    }
    items
}

fn release_0_6_0() -> Vec<Item> {
    use Kind::{Fixed, Improved, New};
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    let mut items = vec![
        item(
            New,
            || AppIcon::Layers.icon(),
            ["Modo estudio", "Studio mode"],
            "Con el botón de dos columnas del panel de escenas, la escena que eliges se prepara en la vista previa sin salir en directo, con lo que está en directo al lado (también en el lienzo vertical). «Pasar a directo» o Ctrl+Mayús+T la llevan al directo con la transición de la barra inferior.",
            "With the two-column button in the scenes panel, the scene you pick is prepared in the preview without going live, with what's on air beside it (on the vertical canvas too). “Go live with it” or Ctrl+Shift+T takes it live with the transition from the bottom bar.",
        ),
        item(
            New,
            || AppIcon::Record.icon(),
            ["Grabar en MKV", "Record to MKV"],
            "En Ajustes → Grabación → Formato. Si la app se cierra de golpe o se va la luz, el MKV conserva todo lo grabado hasta unos segundos antes. El MP4 sigue siendo el que se abre en todas partes. Si importas de OBS y grababas en MKV, se mantiene.",
            "In Settings → Recording → Format. If the app quits suddenly or the power goes out, the MKV keeps everything recorded up to a few seconds before. MP4 is still the one that opens everywhere. If you import from OBS and recorded to MKV, that is kept.",
        ),
        item(
            New,
            || AppIcon::SlidersHorizontal.icon(),
            ["Atajos a tu gusto", "Shortcuts your way"],
            "En Ajustes → General → Atajos de teclado: pulsa «Cambiar» y las teclas que quieras para emitir, grabar, silenciar el micrófono y guardar clips. Se puede quitar un atajo o volver al de siempre.",
            "In Settings → General → Keyboard shortcuts: press “Change” and the keys you want to go live, record, mute the microphone and save clips. A shortcut can be removed or set back to the usual one.",
        ),
    ];
    if !cfg!(target_os = "macos") {
        items.push(item(
            New,
            || AppIcon::SlidersHorizontal.icon(),
            ["Atajos con la app en segundo plano", "Shortcuts with the app in the background"],
            "Actívalo en la misma sección y los atajos funcionan aunque estés en un juego u otra app. En Linux, la primera vez el escritorio pregunta si los permites.",
            "Turn it on in the same section and the shortcuts work even while you're in a game or another app. On Linux, the desktop asks the first time whether to allow them.",
        ));
    }
    items.extend([
        item(
            Improved,
            || AppIcon::Monitor.icon(),
            ["Capturas que no se ven, en reposo", "Captures you can't see, at rest"],
            "Las pantallas y ventanas de otras escenas siguen abiertas en directo (para cambiar al instante) pero sólo copian una imagen por segundo hasta que su escena sale: menos trabajo para el procesador.",
            "Screens and windows from other scenes stay open while live (to switch instantly) but copy only one frame per second until their scene is shown: less work for the processor.",
        ),
        item(
            Fixed,
            || AppIcon::MessageSquare.icon(),
            ["Chat de Kick", "Kick chat"],
            "Si Kick rechaza el chat, se dice en vez de quedarse en «Conectado»; al escribir el canal se espera a que termines; los mensajes llegan agrupados como los de Twitch; y el campo del canal se pone al día al conectar o desconectar.",
            "If Kick refuses the chat, it says so instead of staying on “Connected”; typing the channel waits until you finish; messages arrive grouped like Twitch's; and the channel field updates when you connect or disconnect.",
        ),
        item(
            Fixed,
            || AppIcon::Radio.icon(),
            ["Categoría vacía en Kick", "Empty category on Kick"],
            "Kick no deja quitar la categoría: ahora se avisa de que se queda la que tenía.",
            "Kick doesn't let you clear the category: now it tells you the old one stays.",
        ),
        item(
            Fixed,
            || AppIcon::Wrench.icon(),
            ["Prueba de conexión más fiable", "More reliable connection test"],
            "Si el IPv6 de tu red falla, prueba el IPv4; la subida ya no cuenta el saludo cifrado ni sale alta al empezar, y la bajada termina al llegar todo.",
            "If your network's IPv6 fails it tries IPv4; the upload no longer counts the encryption handshake nor reads high at the start, and the download ends once everything arrives.",
        ),
        item(
            Fixed,
            || AppIcon::Send.icon(),
            ["Un solo aviso para los comandos sin chat", "One notice for commands without chat"],
            "Un /comando sin chat de Twitch conectado muestra un único aviso.",
            "A /command without Twitch chat connected shows a single notice.",
        ),
        item(
            Fixed,
            || AppIcon::Record.icon(),
            ["Clips sin cortes de audio", "Clips without audio gaps"],
            "Activar o parar «Pistas separadas» en directo ya no deja un hueco de audio en los clips.",
            "Turning “Separate tracks” on or off while live no longer leaves an audio gap in clips.",
        ),
    ]);
    items
}

fn release_0_5_0() -> Vec<Item> {
    use Kind::{Fixed, Improved, New};
    let item = |kind, icon, title, es: &str, en: &str| Item { kind, icon, title, detail: [es.into(), en.into()] };
    vec![
        // Funciones nuevas.
        item(
            New,
            || AppIcon::Wrench.icon(),
            ["Asistente de configuración", "Setup assistant"],
            "Revisa tu equipo, mide tu conexión (con el juego y la música que uses a la vez) y te recomienda resolución, fps y bitrate. Se abre al instalar y desde Ajustes.",
            "Checks your computer, measures your connection (counting the game and music you use at the same time) and recommends resolution, fps and bitrate. It opens on install and from Settings.",
        ),
        item(
            New,
            || AppIcon::Wrench.icon(),
            ["El asistente te dice qué esperar", "The assistant tells you what to expect"],
            "Sabe si vas por cable, wifi, datos móviles o satélite (Starlink, Viasat, HughesNet) y sube 40 s a ritmo de directo midiendo el retardo con el servidor de tu plataforma. Con eso te avisa de lo que pasará en directo y por qué: parones del satélite, bajones del wifi, el router que se llena, el juego que comparte la gráfica o el portátil sin cargador.",
            "It knows whether you're on cable, wifi, mobile data or satellite (Starlink, Viasat, HughesNet) and uploads for 40 s at stream pace while measuring the delay to your platform's server. With that it tells you what will happen live and why: satellite pauses, wifi drops, a router that fills up, a game sharing the graphics card or a laptop without its charger.",
        ),
        item(
            New,
            || AppIcon::Wrench.icon(),
            ["Modo equipo modesto", "Modest computer mode"],
            "En Ajustes → Vídeo: vista previa más pequeña y a 30 fps, cámara a 720p y una sola codificación si grabas mientras emites. El asistente lo activa sólo en equipos justos (sin codificador en la gráfica, pocos núcleos o poca memoria). La calidad del directo no cambia.",
            "In Settings → Video: smaller 30 fps preview, camera at 720p and a single encode when you record while streaming. The assistant turns it on only for tight computers (no graphics encoder, few cores or little memory). Stream quality doesn't change.",
        ),
        item(
            New,
            || AppIcon::Record.icon(),
            ["Clips y shorts", "Clips and shorts"],
            "En directo, mantén pulsado «Clip» (lienzo horizontal) o «Short» (vertical) para empezar y otra vez para parar, hasta 3 minutos. Ctrl+Mayús+C y Ctrl+Mayús+X (⌘ en macOS) guardan el último minuto al instante. Llevan el título del directo y el audio de la grabación, y el aviso tiene «Mostrar en carpeta».",
            "While live, hold “Clip” (horizontal canvas) or “Short” (vertical) to start and again to stop, up to 3 minutes. Ctrl+Shift+C and Ctrl+Shift+X (⌘ on macOS) save the last minute right away. They carry the stream title and the recording's audio, and the notice has “Show in folder”.",
        ),
        item(
            New,
            || AppIcon::Users.icon(),
            ["Seguidores de Twitch", "Twitch followers"],
            "Cada nuevo seguidor sale en el chat y, si tienes la fuente «Alertas de Twitch», también en el directo (se puede apagar en la fuente). Si conectaste Twitch con una versión anterior, desconecta y vuelve a conectar para dar el permiso.",
            "Every new follower shows up in the chat and, with the “Twitch alerts” source, on the stream too (it can be turned off in the source). If you connected Twitch with an earlier version, disconnect and reconnect to grant the permission.",
        ),
        item(
            New,
            || AppIcon::MessageSquare.icon(),
            ["Chat de Kick", "Kick chat"],
            "El chat de Kick se lee junto al de Twitch y YouTube con sólo poner tu canal en Ajustes → Emisión → Kick. Conecta tu cuenta (con tu propia app de Kick) para escribir desde aquí. En directo sólo se ven los chats de los destinos que emiten.",
            "Kick chat shows next to Twitch and YouTube once you set your channel in Settings → Stream → Kick. Connect your account (with your own Kick app) to write from here. While live, only the chats of destinations that are streaming show.",
        ),
        item(
            New,
            || AppIcon::Radio.icon(),
            ["Título y categoría en todas las plataformas", "Title and category on every platform"],
            "«Información del stream» cambia a la vez el título, la categoría y las etiquetas de Twitch y Kick, y el título del directo de YouTube. Elige dónde en «Aplicar en».",
            "“Stream info” changes the title, category and tags on Twitch and Kick, and the title of the YouTube stream, all at once. Pick where under “Apply to”.",
        ),
        item(
            New,
            || AppIcon::Smartphone.icon(),
            ["Claves nuevas de Instagram y TikTok", "New Instagram and TikTok keys"],
            "Su clave sirve para un solo directo: al emitir otra vez, te pide la nueva con un enlace a su página, sin pasar por Ajustes.",
            "Their key works for one stream only: when you go live again, it asks for the new one with a link to their page, without going to Settings.",
        ),
        item(
            New,
            || AppIcon::Record.icon(),
            ["Lo que suena en el directo y lo que se graba", "What plays on the stream and what gets recorded"],
            "Cada canal del mezclador tiene dos botones: directo y grabación. Por ejemplo, la música suena en el directo pero la grabación queda sólo con tu voz y el juego.",
            "Each mixer channel has two buttons: stream and recording. For example, music plays on the stream while the recording keeps only your voice and the game.",
        ),
        item(
            New,
            || Icon::new(IconName::Menu),
            ["Cada canal en su pista", "Each channel on its own track"],
            "En Ajustes → Grabación, el MP4 puede llevar una pista por canal para ajustarlas al editar. La primera es la mezcla y suena en cualquier reproductor.",
            "In Settings → Recording, the MP4 can carry one track per channel to adjust them while editing. The first is the mix and plays anywhere.",
        ),
        item(
            New,
            || AppIcon::Radio.icon(),
            ["Grabar cada directo", "Record every stream"],
            "Actívalo en Ajustes → Grabación: la grabación empieza y termina con la transmisión.",
            "Turn it on in Settings → Recording: recording starts and stops with the stream.",
        ),
        item(
            New,
            || AppIcon::MicOff.icon(),
            ["Micrófono: atajo y retraso", "Microphone: shortcut and delay"],
            "Ctrl+Mayús+M (⌘ en macOS) silencia y vuelve a abrir el micrófono. En Ajustes → Audio puedes retrasarlo para que tu voz vaya a la par que la cámara.",
            "Ctrl+Shift+M (⌘ on macOS) mutes and unmutes the microphone. In Settings → Audio you can delay it so your voice matches the camera.",
        ),
        item(
            New,
            || AppIcon::Megaphone.icon(),
            ["Avisos cuando un destino se cae", "Notices when a destination drops"],
            "Si un destino pierde la conexión, vuelve o se rinde, te avisa al momento, y la barra de estado dice cuándo ya no le llega a nadie. Con una clave rechazada deja de insistir a los tres intentos y su fila tiene «Reintentar».",
            "If a destination loses its connection, comes back or gives up, you're told right away, and the status bar says when nobody is receiving the stream. With a rejected key it stops after three tries and its row has “Retry”.",
        ),
        item(
            New,
            || AppIcon::Megaphone.icon(),
            ["Por qué se corta la imagen", "Why the picture stutters"],
            "Si en directo se pierden imágenes, te dice si es la gráfica (un juego usándola a fondo), el procesador o la conexión, y qué puedes hacer.",
            "If frames are lost while live, it tells you whether it's the graphics card (a game using it fully), the processor or the connection, and what you can do.",
        ),
        item(
            New,
            || AppIcon::LogIn.icon(),
            ["Conecta Twitch con tu propia app", "Connect Twitch with your own app"],
            "Si tu versión no trae Client ID de Twitch, pégalo en Ajustes → Emisión → Twitch y conecta para cambiar el título y la categoría desde aquí.",
            "If your build has no Twitch Client ID, paste one in Settings → Stream → Twitch and connect to change the title and category from here.",
        ),
        // Ajustes: lo que ya había, mejor.
        item(
            Improved,
            || AppIcon::Radio.icon(),
            ["Mejor con conexiones inestables", "Better on unsteady connections"],
            "Con Starlink o wifi, la app nota antes el atasco, baja la calidad y vuelve a subirla con cuidado, sin cortar el directo por un parón de unos segundos.",
            "On Starlink or wifi, the app notices congestion sooner, lowers the quality and raises it back carefully, without dropping the stream over a few seconds' pause.",
        ),
        item(
            Improved,
            || AppIcon::Wrench.icon(),
            ["Más ligera en equipos modestos", "Lighter on modest computers"],
            "Menos copias de cada imagen, vista previa a 30 fps en directo con el modo ahorro, x264 ajustado a tu procesador y una sola codificación si grabas y emites sin codificador en la gráfica. Sin él, Twitch recibe la emisión normal en vez de Enhanced Broadcasting.",
            "Fewer copies of each frame, a 30 fps preview while live in eco mode, x264 tuned to your processor and a single encode when recording and streaming without a graphics encoder. Without one, Twitch gets the regular stream instead of Enhanced Broadcasting.",
        ),
        item(
            Improved,
            || AppIcon::SlidersVertical.icon(),
            ["El mezclador, también en columnas", "The mixer, in columns too"],
            "Con el botón de la cabecera del mezclador, cada canal pasa a ser una columna con su vúmetro y su volumen en vertical, y caben todos de un vistazo.",
            "With the button in the mixer's header, each channel becomes a column with its meter and volume upright, so they all fit at a glance.",
        ),
        item(
            Improved,
            || AppIcon::Lock.icon(),
            ["Menos sustos en directo", "Fewer surprises while live"],
            "Ctrl+Mayús+S (⌘ en macOS) en directo pregunta antes de cortar, borrar una escena pide confirmación y los destinos que emiten no se pueden editar por error.",
            "Ctrl+Shift+S (⌘ on macOS) while live asks before stopping, deleting a scene asks first and destinations that are streaming can't be edited by mistake.",
        ),
        item(
            Improved,
            || AppIcon::SlidersHorizontal.icon(),
            ["Ajustes más claros", "Clearer settings"],
            "Un bitrate o una carpeta que no valen se marcan al momento. Si una plataforma limita el bitrate, su destino lo dice, y lo que sólo cambia en el próximo directo lo avisa.",
            "A bitrate or folder that won't work is flagged right away. If a platform caps the bitrate, its destination says so, and settings that only apply from the next stream tell you.",
        ),
        item(
            Improved,
            || AppIcon::MessageSquare.icon(),
            ["Menciones de moderador", "Moderator mentions"],
            "Si un moderador te menciona con tu usuario de Twitch o Kick, su mensaje se destaca y queda fijado aunque el chat siga avanzando.",
            "If a moderator mentions your Twitch or Kick username, their message is highlighted and stays pinned while the chat moves on.",
        ),
        item(
            Improved,
            || AppIcon::Play.icon(),
            ["El primer directo arranca antes", "The first stream starts sooner"],
            "Los codificadores de la gráfica se prueban en segundo plano al abrir la app, no al pulsar «Emitir».",
            "The graphics encoders are tested in the background when the app opens, not when you press “Go live”.",
        ),
        // Arreglos.
        item(
            Fixed,
            || AppIcon::Layers.icon(),
            ["Todo cabe en cualquier ventana", "Everything fits any window"],
            "Los textos largos ya no se salen de sus cajas (el asistente, las conexiones de Twitch, YouTube y Kick, el nombre de la escena y los títulos de los paneles). El asistente, las novedades y Ajustes se adaptan al alto de la ventana. Con un tamaño de interfaz grande en una ventana pequeña se usa el mayor que cabe, y vuelve el tuyo al agrandarla.",
            "Long text no longer spills out of its boxes (the assistant, the Twitch, YouTube and Kick connections, the scene name and panel titles). The assistant, What's new and Settings adapt to the window height. With a large interface size in a small window, the biggest that fits is used, and yours comes back when you enlarge it.",
        ),
        item(
            Fixed,
            || AppIcon::Layers.icon(),
            ["Tiradores que se salen del lienzo", "Handles that stick out of the canvas"],
            "Una fuente más grande que el lienzo vertical (una pantalla que lo rellena) se puede agarrar por sus tiradores aunque queden encima del horizontal, sin que la app salte a editar el otro lienzo. Los que quedarían fuera de la vista previa se ven en su borde.",
            "A source bigger than the vertical canvas (a screen filling it) can be grabbed by its handles even when they sit over the horizontal one, without the app jumping to edit the other canvas. Handles that would fall outside the preview show at its edge.",
        ),
        item(
            Fixed,
            || AppIcon::Volume.icon(),
            ["Audio de juegos sin cortes", "Game audio without dropouts"],
            "El audio de una aplicación capturada aparte ya no se entrecorta en el directo ni en la grabación, y el audio del sistema se vuelve a abrir solo si se cae.",
            "Audio captured from a single app no longer stutters on the stream or in the recording, and system audio reopens by itself if it drops.",
        ),
        item(
            Fixed,
            || AppIcon::Film.icon(),
            ["Clips más fiables", "More reliable clips"],
            "Ya no se cortan al cerrar la app ni llenan la memoria, y avisan si falta espacio o si salieron sin sonido.",
            "They're no longer cut off when you quit the app or fill up the memory, and they tell you if space runs out or they came out silent.",
        ),
        item(
            Fixed,
            || AppIcon::Record.icon(),
            ["Grabación más segura", "Safer recording"],
            "Si el equipo no puede grabar en HEVC, graba en H.264 y te lo dice. Con un disco lento ya no se llena la memoria.",
            "If the computer can't record in HEVC, it records in H.264 and tells you. A slow disk no longer fills up the memory.",
        ),
        item(
            Fixed,
            || AppIcon::RotateCcw.icon(),
            ["Un codificador atascado se recupera", "A stuck encoder recovers"],
            "Si el codificador deja de responder se crea otro, y si la gráfica falla una y otra vez se pasa al procesador, sin parar el directo.",
            "If the encoder stops responding a new one is created, and if the graphics card fails again and again it switches to the processor, without stopping the stream.",
        ),
        item(
            Fixed,
            || AppIcon::Radio.icon(),
            ["Un destino mal escrito no para a los demás", "A mistyped destination doesn't stop the others"],
            "Una URL de servidor que no vale deja fuera sólo a ese destino y te dice cuál es.",
            "A server URL that doesn't work only leaves that destination out, and tells you which one.",
        ),
        item(
            Fixed,
            || AppIcon::BadgeCheck.icon(),
            ["Tus ajustes, a salvo", "Your settings, safe"],
            "Un archivo de ajustes dañado se recupera por partes en vez de perderse entero, y te avisa si no se pueden guardar.",
            "A damaged settings file is recovered piece by piece instead of being lost, and you're told if settings can't be saved.",
        ),
        item(
            Fixed,
            || AppIcon::MessagesSquare.icon(),
            ["Chat y cuentas", "Chat and accounts"],
            "Los emotes que no cargan se vuelven a intentar; si caducó la sesión, al escribir te lo dice; los errores de YouTube y de la búsqueda de categorías se ven; los seguidores de Twitch no se pierden al caducar la sesión; «Actualizar» ya no envía dos veces y desconectar Kick revoca también el acceso guardado.",
            "Emotes that fail to load are retried; if your session expired, sending tells you; YouTube and category search errors show; Twitch followers aren't lost when the session expires; “Update” no longer sends twice, and disconnecting Kick also revokes the stored access.",
        ),
        item(
            Fixed,
            || AppIcon::Pencil.icon(),
            ["Detalles de los ajustes", "Settings details"],
            "Un intervalo de keyframes importado aparece en la lista, el asistente ya no deja el bitrate vertical por encima del recomendado, los textos de ejemplo de Kick están traducidos y Linux y Windows tienen sus propias instrucciones (y medidas en píxeles).",
            "An imported keyframe interval shows in the list, the assistant no longer leaves the vertical bitrate above the recommended one, Kick's example texts are translated and Linux and Windows have their own instructions (and sizes in pixels).",
        ),
    ]
}

fn release_0_4_0() -> Vec<Item> {
    // Atajos como se escriben en cada sistema.
    let key = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" };
    let mut items = vec![
        Item {
            kind: Kind::New,
            icon: || AppIcon::Volume.icon(),
            title: ["El audio de cada aplicación, aparte", "Each app's audio, on its own"],
            detail: [
                "Con el botón + del mezclador, el navegador, un juego o la música tienen su propio canal y volumen, y dejan de sonar en «Audio del sistema».".into(),
                "Use the mixer's + button to give the browser, a game or your music its own channel and volume; it then leaves “System audio”.".into(),
            ],
        },
        Item {
            kind: Kind::New,
            icon: || AppIcon::Layers.icon(),
            title: ["Ajustar y ordenar fuentes", "Fit and arrange sources"],
            detail: [
                format!(
                    "Clic derecho sobre una fuente, en la lista o en el lienzo: ajustar al lienzo ({key}F), rellenarlo, centrar, traer al frente o enviar al fondo ({key}↑ y {key}↓; con Mayús, hasta el final)."
                ),
                format!(
                    "Right-click a source, in the list or on the canvas: fit to the canvas ({key}F), fill it, center, bring to front or send to back ({key}↑ and {key}↓; with Shift, all the way)."
                ),
            ],
        },
        Item {
            kind: Kind::New,
            icon: || Icon::new(IconName::Eye),
            title: ["Ocultar en un solo lienzo", "Hide on one canvas only"],
            detail: [
                "Con el lienzo vertical activo, cada fuente tiene dos ojos, H y V: ocúltala en el horizontal sin tocar el vertical, o al revés.".into(),
                "With the vertical canvas on, each source has two eyes, H and V: hide it on the horizontal canvas and keep it on the vertical one, or the other way round.".into(),
            ],
        },
    ];
    if cfg!(windows) {
        items.push(Item {
            kind: Kind::New,
            icon: || AppIcon::Monitor.icon(),
            title: ["Primera versión para Windows", "First version for Windows"],
            detail: [
                "Captura de pantallas y ventanas, y codificación por hardware con NVIDIA, AMD e Intel. Es una vista previa: cuéntanos qué falla.".into(),
                "Screen and window capture, and hardware encoding on NVIDIA, AMD and Intel. It is a preview: tell us what breaks.".into(),
            ],
        });
    }
    items
}

/// «1.2.3» → (1, 2, 3); lo que no se entiende cuenta como 0.
fn parse(version: &str) -> (u32, u32, u32) {
    let mut parts = version.trim().split('.').map(|p| p.parse().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// Las versiones con novedades posteriores a `seen` y hasta la actual.
fn unseen(seen: &str) -> Vec<&'static Release> {
    let (seen, current) = (parse(seen), parse(env!("CARGO_PKG_VERSION")));
    RELEASES.iter().filter(|r| parse(r.version) > seen && parse(r.version) <= current).collect()
}

/// Si hay novedades que enseñar al arrancar tras actualizar desde `seen`.
pub fn pending(seen: &str) -> bool {
    seen != env!("CARGO_PKG_VERSION") && !unseen(seen).is_empty()
}

/// Abre las novedades desde la versión `seen` (todas las conocidas con `None`).
pub fn open(seen: Option<&str>, window: &mut Window, cx: &mut App) {
    let mut releases = unseen(seen.unwrap_or("0.0.0"));
    if releases.is_empty() {
        // Desde Ajustes: al menos las de la última versión.
        releases.extend(RELEASES.first());
    }
    window.open_dialog(cx, move |dialog, window, cx| {
        // La lista se desplaza; con la ventana pequeña o el zoom alto, más corta
        // para que «Entendido» siga a la vista.
        let list_max = (window.viewport_size().height - px(LIST_RESERVED)).min(px(520.)).max(px(120.));
        let width = px(540.).min(window.viewport_size().width - px(32.));
        dialog
            .w(width)
            .child(div().debug_selector(|| "whats-new-body".into()).child(body(&releases, list_max, cx)))
            .footer(DialogFooter::new().child(DialogClose::new().trigger(|b: Button| b.primary().label(tr("Entendido", "Got it")))))
    });
}

/// Alto que ocupan, fuera de la lista, el título, el pie y los márgenes.
const LIST_RESERVED: f32 = 250.;

fn body(releases: &[&'static Release], list_max: Pixels, cx: &App) -> Div {
    let theme = cx.theme();
    let english = crate::i18n::is_english();
    let list = v_flex()
        .max_h(list_max)
        .gap_5()
        .overflow_y_scrollbar()
        .children(releases.iter().map(|release| {
            v_flex()
                .gap_4()
                .when(releases.len() > 1, |el| {
                    el.child(div().text_xs().font_medium().text_color(theme.muted_foreground).child(trf!("Versión {}", "Version {}", release.version)))
                })
                .children(Kind::ALL.into_iter().filter_map(|kind| {
                    let items: Vec<Item> = (release.items)().into_iter().filter(|i| i.kind == kind).collect();
                    (!items.is_empty()).then(|| section(kind, items, english, cx))
                }))
        }));
    v_flex()
        .gap_4()
        .child(
            v_flex()
                .gap_0p5()
                .child(div().text_lg().font_semibold().child(tr("Novedades", "What's new")))
                .child(div().text_sm().text_color(theme.muted_foreground).child(match releases {
                    [only] => trf!("{} {}", "{} {}", crate::APP_NAME, only.version),
                    _ => trf!("Lo nuevo en {} desde tu última versión", "New in {} since your last version", crate::APP_NAME),
                })),
        )
        .child(list)
}

/// Un apartado de una versión: su título y sus novedades.
fn section(kind: Kind, items: Vec<Item>, english: bool, cx: &App) -> Div {
    let theme = cx.theme();
    let pick = |pair: [&'static str; 2]| if english { pair[1] } else { pair[0] };
    v_flex()
        .gap_3()
        .child(div().text_sm().font_semibold().child(kind.heading()))
        .children(items.into_iter().map(|item| {
                    let [es, en] = item.detail;
                    h_flex()
                        .items_start()
                        .gap_3()
                        .child(
                            div()
                                .flex_none()
                                .size(px(30.))
                                .rounded_full()
                                .bg(super::palette::accent().opacity(0.14))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child((item.icon)().size(px(16.)).text_color(super::palette::accent())),
                        )
                        .child(
                            v_flex()
                                .gap_0p5()
                                .min_w_0()
                                .child(div().text_sm().font_medium().child(pick(item.title)))
                                .child(div().text_sm().text_color(theme.muted_foreground).child(if english { en } else { es })),
                        )
                }))
}

#[cfg(test)]
mod tests {
    use super::{Kind, RELEASES, parse, pending};

    #[test]
    fn news_show_once_after_updating() {
        let current = env!("CARGO_PKG_VERSION");
        assert!(!pending(current), "ya vistas");
        assert!(pending(""), "configuración de antes de que existieran las novedades");
        assert!(pending("0.3.0") == (parse(current) >= (0, 4, 0)));
        assert!(!pending("99.0.0"), "una versión más nueva que esta no tiene nada que enseñar");
        assert!(parse("0.10.2") > parse("0.9.9"));
        for release in RELEASES {
            assert!(!(release.items)().is_empty(), "{}", release.version);
        }
    }

    #[test]
    fn news_for_0_8_6_tell_about_hidden_scene_changes() {
        let titles: Vec<&str> = (release("0.8.6").items)().iter().map(|i| i.title[0]).collect();
        assert!(titles.iter().any(|t| t.contains("escena")), "{titles:?}");
    }

    #[test]
    fn news_for_0_8_7_tell_about_application_audio() {
        let titles: Vec<&str> = (release("0.8.7").items)().iter().map(|i| i.title[0]).collect();
        if cfg!(windows) {
            assert!(titles.iter().any(|t| t.contains("Audio de aplicaciones")), "{titles:?}");
        }
    }

    #[test]
    fn news_for_0_9_0_explain_automatic_quality() {
        let items = (release("0.9.0").items)();
        assert!(items.iter().any(|item| item.title[0].contains("calidad automática")));
        assert!(items.iter().all(|item| item.detail.iter().all(|s| !s.is_empty())));
    }

    #[test]
    fn news_for_0_9_1_explain_bitrate_recovery() {
        let items = (release("0.9.1").items)();
        assert!(items.iter().any(|item| item.title[0].contains("bitrate")));
        assert!(items.iter().all(|item| item.detail.iter().all(|s| !s.is_empty())));
    }

    #[test]
    fn news_for_0_9_2_explain_game_quality() {
        assert_eq!(RELEASES[0].version, "0.9.2");
        assert_eq!(RELEASES[0].version, env!("CARGO_PKG_VERSION"));
        let items = (RELEASES[0].items)();
        assert!(items.iter().any(|item| item.title[0].contains("60 fps")));
        assert!(items.iter().all(|item| item.detail.iter().all(|s| !s.is_empty())));
    }

    #[test]
    fn news_for_0_8_9_tell_about_recovery() {
        let items = (release("0.8.9").items)();
        assert!(items.iter().any(|item| item.title[0] == "Recuperación del bitrate"));
        if cfg!(windows) {
            assert!(items.iter().any(|item| item.title[0] == "Recuperación de la captura de ventanas"));
        }
    }

    #[test]
    fn news_for_0_8_8_tell_about_upload_measurement() {
        let items = (release("0.8.8").items)();
        assert!(items.iter().any(|item| item.title[0].contains("Medición de subida")));
    }

    #[test]
    fn news_for_0_8_5_tell_about_the_dynamic_bitrate() {
        let titles: Vec<&str> = (release("0.8.5").items)().iter().map(|i| i.title[0]).collect();
        assert!(titles.iter().any(|t| t.contains("calidad")), "{titles:?}");
    }

    #[test]
    fn news_for_0_8_4_tell_about_the_slow_start() {
        let titles: Vec<&str> = (release("0.8.4").items)().iter().map(|i| i.title[0]).collect();
        assert!(titles.iter().any(|t| t.contains("arranque lento")), "{titles:?}");
    }

    #[test]
    fn news_for_0_8_3_tell_about_twitch_encoders() {
        let titles: Vec<&str> = (release("0.8.3").items)().iter().map(|i| i.title[0]).collect();
        if !cfg!(target_os = "macos") {
            assert!(titles.iter().any(|t| t.contains("Twitch Enhanced")), "{titles:?}");
        }
    }

    #[test]
    fn news_for_0_8_2_tell_about_twitch() {
        let titles: Vec<&str> = (release("0.8.2").items)().iter().map(|i| i.title[0]).collect();
        if !cfg!(target_os = "macos") {
            assert!(titles.iter().any(|t| t.contains("Twitch")), "{titles:?}");
        }
    }

    #[test]
    fn news_for_0_8_1_tell_about_startup_and_twitch() {
        let titles: Vec<&str> = (release("0.8.1").items)().iter().map(|i| i.title[0]).collect();
        if !cfg!(target_os = "macos") {
            assert!(titles.iter().any(|t| t.contains("nada más abrir")), "{titles:?}");
            assert!(titles.iter().any(|t| t.contains("Twitch")), "{titles:?}");
        }
    }

    #[test]
    fn news_for_0_8_0_tell_about_updates() {
        let titles: Vec<&str> = (release("0.8.0").items)().iter().map(|i| i.title[0]).collect();
        assert!(titles.iter().any(|t| t.contains("codificadores") || t.contains("driver")), "{titles:?}");
        if cfg!(windows) {
            assert!(titles.contains(&"Actualizaciones desde la app"), "{titles:?}");
            assert!(titles.iter().any(|t| t.contains("chasquidos")), "{titles:?}");
        }
    }

    #[test]
    fn news_for_0_7_0_tell_about_web_pages_and_the_cutout() {
        let items = (release("0.7.0").items)();
        let text: Vec<String> = items.iter().map(|i| format!("{} {}", i.title[0], i.detail[0]).to_lowercase()).collect();
        assert!(text.iter().any(|t| t.contains("revisa la dirección") || t.contains("antes de emitir")), "{text:?}");
        if !cfg!(target_os = "macos") {
            assert!(items.iter().any(|i| i.kind == Kind::New && i.title[0].contains("Páginas web")), "{text:?}");
            assert!(items.iter().any(|i| i.kind == Kind::New && i.title[0].contains("Quitar el fondo")), "{text:?}");
            assert!(text.iter().any(|t| t.contains("chrome") && t.contains("edge")), "dice qué navegador hace falta: {text:?}");
        }
    }

    #[test]
    fn news_for_0_6_0_tell_about_mkv_shortcuts_and_studio_mode() {
        let titles: Vec<String> = (release("0.6.0").items)().iter().map(|i| i.title[0].to_lowercase()).collect();
        assert!(titles.iter().any(|t| t.contains("mkv")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("atajo")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("modo estudio")), "{titles:?}");
    }

    fn release(version: &str) -> &'static super::Release {
        RELEASES.iter().find(|r| r.version == version).unwrap()
    }

    #[test]
    fn news_for_0_5_0_tell_about_audio_outputs() {
        let titles: Vec<String> = (release("0.5.0").items)().iter().map(|i| i.title[0].to_lowercase()).collect();
        assert!(titles.iter().any(|t| t.contains("grab")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("pista")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("directo")), "{titles:?}");
    }

    #[test]
    fn news_for_0_5_0_tell_about_kick_and_followers() {
        let titles: Vec<String> = (release("0.5.0").items)().iter().map(|i| i.title[0].to_lowercase()).collect();
        assert!(titles.iter().any(|t| t.contains("seguidores")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("kick")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("título") && t.contains("plataformas")), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("audio de juegos")), "{titles:?}");
    }

    #[test]
    fn news_for_0_5_0_tell_about_instagram_and_tiktok_keys() {
        let titles: Vec<String> = (release("0.5.0").items)().iter().map(|i| i.title[0].to_lowercase()).collect();
        assert!(titles.iter().any(|t| t.contains("instagram") && t.contains("tiktok")), "{titles:?}");
    }

    #[test]
    fn news_for_0_5_0_tell_about_the_setup_assistant() {
        let titles: Vec<String> = (release("0.5.0").items)().iter().map(|i| i.title[0].to_lowercase()).collect();
        assert!(titles.iter().any(|t| t.contains("asistente")), "{titles:?}");
    }

    #[test]
    fn news_are_split_into_new_features_improvements_and_fixes() {
        let items = (release("0.5.0").items)();
        let kind_of = |needle: &str| {
            items.iter().find(|i| i.title[0].to_lowercase().contains(needle)).map(|i| i.kind).unwrap_or_else(|| panic!("falta «{needle}»"))
        };
        assert_eq!(kind_of("asistente"), Kind::New);
        assert_eq!(kind_of("conexiones inestables"), Kind::Improved);
        assert_eq!(kind_of("audio de juegos"), Kind::Fixed);
        assert_eq!(kind_of("clips más fiables"), Kind::Fixed);
        assert_eq!(kind_of("se corta"), Kind::New);
        // Cada apartado, en su orden: primero lo nuevo, después ajustes y arreglos.
        let kinds: Vec<Kind> = items.iter().map(|i| i.kind).collect();
        assert!(kinds.windows(2).all(|w| w[0] <= w[1]), "{kinds:?}");
    }

    #[test]
    fn news_for_0_5_0_tell_about_clips() {
        let titles: Vec<String> = (release("0.5.0").items)().iter().map(|i| i.title[0].to_lowercase()).collect();
        assert!(titles.iter().any(|t| t.contains("short")), "{titles:?}");
    }
}
