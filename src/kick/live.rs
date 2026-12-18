//! ¿Te ve Kick en directo? Kick puede dar por terminado un directo mientras
//! su servidor sigue aceptando el vídeo (le pasó a un directo de casi 6 h):
//! Streamlet no ve ningún error y no reconecta. Mientras se emite a Kick se
//! pregunta a su web si el canal está en directo y, si dice que no, se
//! reconecta sólo la emisión a Kick.

use crate::twitch::http::{self, Body};
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Cada cuánto se pregunta.
pub const CHECK_EVERY: Duration = Duration::from_secs(60);
/// Al empezar (o tras reconectar) Kick tarda en marcar el directo.
pub const GRACE: Duration = Duration::from_secs(180);
/// Respuestas seguidas «no está en directo» para reconectar.
const MISSES: u32 = 2;

/// Lo que dice la ficha pública del canal: `livestream` es `null` sin directo.
pub fn parse_live(body: &[u8]) -> Result<bool> {
    let unexpected = || anyhow!("Kick no devolvió el estado del directo");
    let value: Value = serde_json::from_slice(body).map_err(|_| unexpected())?;
    let Some(livestream) = value.get("livestream") else { return Err(unexpected()) };
    if livestream.is_null() {
        return Ok(false);
    }
    Ok(livestream["is_live"].as_bool().unwrap_or(true))
}

/// Pregunta a Kick si `slug` está en directo (la misma ficha que lee el chat).
pub fn is_live(slug: &str) -> Result<bool> {
    let url = format!("https://kick.com/api/v2/channels/{}", http::encode(slug));
    let response = http::request("GET", &url, &[("User-Agent", super::BROWSER_UA)], Body::None)?;
    if !response.ok() {
        bail!("Kick respondió {}", response.status);
    }
    parse_live(&response.body)
}

/// Decide cuándo reconectar: dos respuestas seguidas «sin directo» pasado el
/// margen del arranque, y sólo si Kick ya mostró el canal en directo (así es
/// seguro que es el canal al que se emite). Una consulta fallida (`None`) no cuenta.
pub struct LiveWatch {
    since: Instant,
    misses: u32,
    seen_live: bool,
}

impl LiveWatch {
    pub fn new(now: Instant) -> Self {
        Self { since: now, misses: 0, seen_live: false }
    }

    /// `true`: hay que reconectar la emisión a Kick (y vuelve a empezar el margen).
    pub fn observe(&mut self, live: Option<bool>, now: Instant) -> bool {
        match live {
            None => {}
            Some(true) => {
                self.misses = 0;
                self.seen_live = true;
            }
            Some(false) if now.saturating_duration_since(self.since) >= GRACE => self.misses += 1,
            Some(false) => {}
        }
        if self.misses < MISSES || !self.seen_live {
            return false;
        }
        *self = Self { seen_live: true, ..Self::new(now) };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{LiveWatch, parse_live, CHECK_EVERY, GRACE};
    use std::time::{Duration, Instant};

    #[test]
    fn reads_whether_the_channel_is_live() {
        assert!(!parse_live(br#"{"id":1,"livestream":null}"#).unwrap());
        assert!(parse_live(br#"{"id":1,"livestream":{"id":9,"is_live":true}}"#).unwrap());
        assert!(!parse_live(br#"{"id":1,"livestream":{"id":9,"is_live":false}}"#).unwrap());
        assert!(parse_live(br#"{"id":1}"#).is_err(), "sin el campo, la web cambió: no se adivina");
        assert!(parse_live(b"<html>").is_err());
    }

    #[test]
    fn reconnects_only_after_two_offline_checks_past_the_start() {
        let t = Instant::now();
        let mut watch = LiveWatch::new(t);
        // Kick tarda en marcar el directo: al empezar no se toca nada.
        assert!(!watch.observe(Some(false), t + CHECK_EVERY));
        assert!(!watch.observe(Some(true), t + CHECK_EVERY * 2));
        assert!(!watch.observe(Some(false), t + GRACE - Duration::from_secs(1)));
        // Pasado el margen, uno solo no basta (la web puede tardar o fallar).
        let after = t + GRACE;
        assert!(!watch.observe(Some(false), after));
        assert!(watch.observe(Some(false), after + CHECK_EVERY), "dos seguidos: se reconecta");
        // Tras reconectar, otra vez el margen.
        let again = after + CHECK_EVERY;
        assert!(!watch.observe(Some(false), again + CHECK_EVERY));
        assert!(!watch.observe(Some(false), again + CHECK_EVERY * 2));
    }

    /// Un canal que nunca sale en directo no es el tuyo (nombre mal escrito
    /// o el chat de otro canal): no se reconecta nunca.
    #[test]
    fn a_channel_never_seen_live_is_left_alone() {
        let t = Instant::now();
        let mut watch = LiveWatch::new(t);
        for i in 1..20 {
            assert!(!watch.observe(Some(false), t + CHECK_EVERY * i));
        }
    }

    #[test]
    fn a_live_answer_or_a_failed_check_do_not_count() {
        let t = Instant::now();
        let mut watch = LiveWatch::new(t);
        let after = t + GRACE;
        assert!(!watch.observe(Some(true), t + CHECK_EVERY));
        assert!(!watch.observe(Some(false), after));
        assert!(!watch.observe(Some(true), after + CHECK_EVERY), "en directo: se olvida el anterior");
        assert!(!watch.observe(Some(false), after + CHECK_EVERY * 2));
        assert!(!watch.observe(None, after + CHECK_EVERY * 3), "si no se pudo preguntar, no cuenta");
        assert!(watch.observe(Some(false), after + CHECK_EVERY * 4));
    }
}
