//! Lo que se aprende de la subida durante un directo: con todas las colas
//! llenas, lo que sale es lo que da la conexión. La calidad automática lo usa
//! en el siguiente directo.

use super::QueueSample;
use std::collections::HashMap;
use std::time::Instant;

/// Lo que ocupan RTMP y los paquetes además del audio y el vídeo.
const OVERHEAD: f64 = 1.05;
/// Muestras con la subida llena (cada 250 ms) para fiarse: 10 s.
const SATURATED_SAMPLES: usize = 40;
/// Menos que esto no da ni para emitir: es un corte, no la subida (kbps).
const BELIEVABLE_KBPS: u32 = 300;
/// Muestras sin cola para decir «da al menos esto»: un minuto.
const CALM_SAMPLES: usize = 240;
/// Muestras paradas seguidas a partir de las que es un corte (1 s), no la
/// pausa de TCP para recuperar un paquete perdido.
const CUT_SAMPLES: usize = 4;

/// Lo que se sabe de la subida tras un rato de directo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEstimate {
    /// Con la subida llena: es lo que da (kbps).
    Measured(u32),
    /// Sin llenarse nunca: da al menos esto (kbps).
    AtLeast(u32),
}

impl LinkEstimate {
    /// La subida que guardar, sabiendo la de antes. Lo medido manda, pero un
    /// directo baja como mucho a la mitad (un mal rato no borra lo sabido) y
    /// una cifra imposible se descarta. «Al menos» sólo corrige una cifra
    /// guardada que se quedó corta, y con margen: si todo salió sin cola, el
    /// siguiente directo puede probar un 50 % más (si no da, se mide otra vez).
    /// Sin cifra no inventa una, que frenaría el siguiente directo sin motivo.
    pub fn learned(self, previous: Option<u32>) -> Option<u32> {
        match self {
            Self::Measured(kbps) if kbps < BELIEVABLE_KBPS => previous,
            Self::Measured(kbps) => Some(previous.map_or(kbps, |p| kbps.max(p / 2))),
            Self::AtLeast(kbps) => previous.map(|p| p.max(kbps.saturating_add(kbps / 2))),
        }
    }
}

#[derive(Default)]
pub struct LinkMeter {
    previous: HashMap<u64, QueueSample>,
    last: Option<Instant>,
    saturated: Vec<u32>,
    calm: Vec<u32>,
    calm_run: usize,
    /// Cuánto lleva cada destino con cola, incluso si los demás van bien.
    backlog: HashMap<u64, usize>,
}

/// El valor que deja por debajo `num`/`den` de las muestras.
fn percentile(values: &[u32], num: usize, den: usize) -> u32 {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[(sorted.len() * num / den).min(sorted.len() - 1)]
}

/// Lo que sale de media con la cola llena. Las pausas cortas cuentan: son
/// TCP recuperando pérdidas, y con un servidor lejano son buena parte del
/// tiempo. Un corte (un segundo o más sin salir nada) no es la subida.
fn sustained(samples: &[u32]) -> u32 {
    let (mut sum, mut count, mut run) = (0u64, 0u64, Vec::new());
    let close_run = |run: &mut Vec<u32>, sum: &mut u64, count: &mut u64| {
        if run.len() < CUT_SAMPLES {
            *sum += run.iter().map(|&v| v as u64).sum::<u64>();
            *count += run.len() as u64;
        }
        run.clear();
    };
    for &kbps in samples {
        if kbps < BELIEVABLE_KBPS {
            run.push(kbps);
        } else {
            close_run(&mut run, &mut sum, &mut count);
            sum += kbps as u64;
            count += 1;
        }
    }
    close_run(&mut run, &mut sum, &mut count);
    sum.checked_div(count).unwrap_or(0) as u32
}

impl LinkMeter {
    /// Una muestra de todas las colas (de los dos lienzos: comparten la subida).
    pub(in crate::engine) fn observe(&mut self, samples: &[QueueSample], audio_kbps: u32, now: Instant) {
        let dt = self.last.replace(now).map(|t| now.saturating_duration_since(t).as_secs_f64());
        let previous = std::mem::take(&mut self.previous);
        self.previous = samples.iter().map(|s| (s.id, *s)).collect();
        if samples.is_empty() || previous.len() != samples.len()
            || samples.iter().any(|s| previous.get(&s.id).is_none_or(|p| p.video_bytes > s.video_bytes))
            || !dt.is_some_and(|s| s > 0.0 && s <= super::FREEZE.as_secs_f64())
        {
            self.saturated.clear();
            self.calm.clear();
            self.calm_run = 0;
            self.backlog.clear();
            return;
        }
        let dt = dt.unwrap();
        let mut video = 0.0;
        let (mut all_full, mut all_calm) = (true, true);
        for s in samples {
            let p = previous[&s.id];
            video += s.video_bytes.saturating_sub(p.video_bytes) as f64 * 8.0 / 1000.0 / dt;
            let full = s.fill >= 0.10 && p.fill >= 0.10;
            let ticks = self.backlog.entry(s.id).or_default();
            *ticks = if full { *ticks + 1 } else { 0 };
            if *ticks == SATURATED_SAMPLES {
                log::warn!("Cola sostenida del destino id={} durante {SATURATED_SAMPLES} muestras", s.id);
            }
            all_full &= full;
            all_calm &= s.calm() && s.overflows == p.overflows;
        }
        let total = ((video + (audio_kbps as usize * samples.len()) as f64) * OVERHEAD) as u32;
        self.calm_run = if all_calm { self.calm_run + 1 } else { 0 };
        // Sólo vale un atasco continuo de todos los destinos. Incluso una
        // cola intermedia rompe la racha sin borrar lo que salió con holgura.
        if !all_full {
            self.saturated.clear();
        }
        // Lo reciente manda (unos diez minutos de cada tipo).
        let (list, keep) = if all_full {
            (&mut self.saturated, 2400)
        } else if all_calm {
            (&mut self.calm, 2400)
        } else {
            return;
        };
        list.push(total);
        if list.len() > keep {
            list.drain(..keep / 2);
        }
    }

    pub fn destinations(&self) -> Vec<u64> {
        let mut ids: Vec<_> = self.previous.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    pub fn estimate(&self) -> Option<LinkEstimate> {
        if self.calm_run >= CALM_SAMPLES {
            // Una congestión antigua no bloquea la recuperación toda la sesión.
            let recent = &self.calm[self.calm.len() - CALM_SAMPLES..];
            let kbps = percentile(recent, 1, 2);
            return (kbps >= BELIEVABLE_KBPS).then_some(LinkEstimate::AtLeast(kbps));
        }
        // Una lectura antigua no debe adquirir una fecha nueva mientras la
        // conexión está volviendo a la normalidad o sólo un destino se atasca.
        if self.saturated.len() >= SATURATED_SAMPLES {
            // Lo que llevó un buen rato sin cola también lo da: unos atascos
            // de segundos (pérdidas en la ruta) no la dejan por debajo.
            let carried = (self.calm.len() >= CALM_SAMPLES).then(|| percentile(&self.calm, 1, 2));
            Some(LinkEstimate::Measured(sustained(&self.saturated).max(carried.unwrap_or(0))))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const TICK: Duration = Duration::from_millis(250);

    fn q(id: u64, fill: f32, video_bytes: u64) -> QueueSample {
        QueueSample { id, fill, overflows: 0, video_bytes, ..Default::default() }
    }

    #[test]
    fn calm_recovers_and_changing_destinations_resets_evidence() {
        let mut m = LinkMeter::default();
        let start = Instant::now();
        for i in 0..310u32 {
            let fill = if i < 60 { 0.5 } else { 0.0 };
            m.observe(&[q(1, fill, u64::from(i) * 31_250)], 160, start + TICK * i);
            if i == 58 { assert!(matches!(m.estimate(), Some(LinkEstimate::Measured(_)))); }
            if i == 62 { assert_eq!(m.estimate(), None); }
        }
        assert!(matches!(m.estimate(), Some(LinkEstimate::AtLeast(_))));
        m.observe(&[q(2, 0.0, 10)], 160, start + TICK * 310);
        assert_eq!(m.estimate(), None);
        assert_eq!(m.destinations(), vec![2]);
    }

    /// Dos destinos con la cola llena sacando 1600 kbps de vídeo cada uno:
    /// la subida da lo que salió entre los dos, con el audio y RTMP.
    #[test]
    fn full_queues_on_every_destination_measure_the_upload() {
        let start = Instant::now();
        let mut m = LinkMeter::default();
        let per_tick = 1600 * 1000 / 8 / 4; // 1600 kbps en 250 ms
        for i in 0..60u64 {
            let bytes = per_tick * i;
            m.observe(&[q(1, 0.4, bytes), q(2, 0.5, bytes)], 160, start + TICK * i as u32);
        }
        let Some(LinkEstimate::Measured(kbps)) = m.estimate() else { panic!("{:?}", m.estimate()) };
        let expected = ((1600 + 160) * 2) as f64 * OVERHEAD;
        assert!((kbps as f64 - expected).abs() < 20.0, "{kbps} ≈ {expected}");
    }

    /// Lo de hoy en Kick: minutos a 5600 kbps sin cola y, entre medias,
    /// atascos de segundos (pérdidas en la ruta) con la cola llena y casi
    /// nada saliendo. La subida es al menos lo que llevó tranquila: los
    /// atascos no la hunden (guardó 2623 y el siguiente directo salió a 480p).
    #[test]
    fn short_jams_do_not_hide_what_the_link_carried() {
        let start = Instant::now();
        let mut m = LinkMeter::default();
        let mut bytes = 0;
        let mut tick = 0u64;
        let mut push = |m: &mut LinkMeter, fill: f32, kbps: u64| {
            bytes += kbps * 1000 / 8 / 4;
            m.observe(&[q(1, fill, bytes)], 160, start + TICK * tick as u32);
            tick += 1;
        };
        for _ in 0..3 {
            for _ in 0..480 {
                push(&mut m, 0.0, 5600);
            }
            for _ in 0..20 {
                push(&mut m, 0.6, 1200);
            }
        }
        assert_eq!(m.estimate(), None, "tres atascos separados no son diez segundos seguidos");
        for _ in 0..24 {
            push(&mut m, 0.6, 1200);
        }
        let Some(LinkEstimate::Measured(kbps)) = m.estimate() else { panic!("{:?}", m.estimate()) };
        let carried = ((5600 + 160) as f64 * OVERHEAD) as u32;
        assert!(kbps >= carried * 95 / 100, "{kbps} < {carried}");
    }

    #[test]
    fn separate_backlogs_do_not_accumulate_or_refresh_a_measurement() {
        let start = Instant::now();
        let mut m = LinkMeter::default();
        for i in 0..126u32 {
            // Incluso una cola intermedia corta la racha. Luego diez segundos completos.
            let fill = if (i < 84 && i % 21 == 20) || i == 125 { 0.08 } else { 0.20 };
            m.observe(&[q(1, fill, u64::from(i) * 31_250)], 160, start + TICK * i);
            if i == 124 {
                assert!(matches!(m.estimate(), Some(LinkEstimate::Measured(_))));
            } else {
                assert_eq!(m.estimate(), None, "muestra {i}");
            }
        }
    }

    /// Con un servidor lejano y pérdidas (Kick a 110 ms), TCP sale a
    /// ráfagas: medio segundo parado recuperando y otro rato a 5000 kbps. La
    /// subida es lo que sale de media, no lo que da en las ráfagas.
    #[test]
    fn bursts_between_short_pauses_measure_the_average() {
        let start = Instant::now();
        let mut m = LinkMeter::default();
        let mut bytes = 0;
        for i in 0..80u64 {
            // De cada cinco muestras, dos paradas y tres a 5000 kbps: 3000 de media.
            if i % 5 >= 2 {
                bytes += 5000 * 1000 / 8 / 4;
            }
            m.observe(&[q(1, 0.5, bytes)], 160, start + TICK * i as u32);
        }
        let Some(LinkEstimate::Measured(kbps)) = m.estimate() else { panic!("{:?}", m.estimate()) };
        let expected = (3000 + 160) as f64 * OVERHEAD;
        assert!((kbps as f64 - expected).abs() < expected * 0.1, "{kbps} ≈ {expected}");
    }

    /// Si sólo un destino se atasca (su servidor), no es la subida: no se mide.
    #[test]
    fn one_slow_destination_does_not_measure_the_upload() {
        let start = Instant::now();
        let mut m = LinkMeter::default();
        for i in 0..20u64 {
            m.observe(&[q(1, 0.6, 50_000 * i), q(2, 0.0, 200_000 * i)], 160, start + TICK * i as u32);
        }
        assert_eq!(m.estimate(), None);
    }

    /// Un rato largo sin cola dice «al menos»: sólo corrige una cifra guardada
    /// que se quedó corta, nunca inventa una.
    /// Un corte de unos segundos (la conexión parada, nada sale) no es la
    /// subida: con las colas llenas se cuenta lo que sale cuando sí sale, y
    /// un directo no baja de golpe a menos de la mitad de lo que se sabía.
    #[test]
    fn a_short_stall_is_not_taken_for_the_upload() {
        let start = Instant::now();
        let mut m = LinkMeter::default();
        let mut bytes = 0;
        for i in 0..60u64 {
            // 3 s parada en medio de 15 s mandando 3000 kbps.
            if !(20..32).contains(&i) {
                bytes += 3000 * 1000 / 8 / 4;
            }
            m.observe(&[q(1, 0.5, bytes)], 160, start + TICK * i as u32);
        }
        let Some(LinkEstimate::Measured(kbps)) = m.estimate() else { panic!("{:?}", m.estimate()) };
        assert!(kbps > 2500, "{kbps}");
        assert!(LinkEstimate::Measured(168).learned(Some(4863)).unwrap() >= 4863 / 2);
        assert_eq!(LinkEstimate::Measured(100).learned(None), None, "menos de lo que hace falta para emitir no se cree");
    }

    /// Unos segundos con la cola llena no bastan para medir: hacen falta diez.
    #[test]
    fn two_seconds_of_backlog_measure_nothing() {
        let start = Instant::now();
        let mut m = LinkMeter::default();
        for i in 0..12u64 {
            m.observe(&[q(1, 0.5, 100_000 * i)], 160, start + TICK * i as u32);
        }
        assert_eq!(m.estimate(), None);
    }

    /// Una cifra corta no se queda para siempre: un minuto sin cola enviando
    /// todo lo que se pide deja probar más en el siguiente directo.
    #[test]
    fn a_calm_stream_lets_the_next_one_try_higher() {
        let est = LinkEstimate::AtLeast(700);
        assert!(est.learned(Some(688)).unwrap() >= 1000, "{:?}", est.learned(Some(688)));
        assert_eq!(LinkEstimate::AtLeast(700).learned(Some(50_000)), Some(50_000));
    }

    #[test]
    fn a_calm_stream_only_raises_a_stale_figure() {
        let start = Instant::now();
        let mut m = LinkMeter::default();
        for i in 0..300u64 {
            m.observe(&[q(1, 0.0, 100_000 * i)], 160, start + TICK * i as u32);
        }
        let Some(est @ LinkEstimate::AtLeast(kbps)) = m.estimate() else { panic!("{:?}", m.estimate()) };
        assert!(kbps > 3000, "{kbps}");
        assert_eq!(est.learned(None), None);
        assert_eq!(est.learned(Some(1000)), Some(kbps * 3 / 2), "y deja probar un poco más");
        assert_eq!(est.learned(Some(50_000)), Some(50_000));
        assert_eq!(LinkEstimate::Measured(2000).learned(Some(50_000)), Some(25_000), "como mucho, la mitad por directo");
        assert_eq!(LinkEstimate::Measured(2000).learned(Some(3000)), Some(2000));
    }
}
