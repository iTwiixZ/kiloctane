//! Mesures détaillées : lecture d'un échantillon et historique d'une heure, en mémoire seulement.
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use crate::live;

/// Une mesure lue à un instant.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub key: String,
    pub group: &'static str,
    pub name: String,
    pub unit: &'static str,
    pub value: f32,
}

/// Une ligne du tableau des mesures : valeur actuelle et extrêmes.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: String,
    pub group: &'static str,
    pub name: String,
    pub unit: &'static str,
    pub now: Option<f32>,
    pub min: f32,
    pub max: f32,
}

/// Durée gardée par l'historique, en secondes.
const HOUR: f64 = 3600.0;

#[derive(Default)]
struct Series {
    group: &'static str,
    name: String,
    unit: &'static str,
    /// (temps en secondes depuis le départ, valeur ou trou)
    points: VecDeque<(f64, Option<f32>)>,
}

/// Historique borné à une heure. Un trou (mesure absente) reste un trou.
#[derive(Default)]
pub struct History {
    order: Vec<String>,
    series: HashMap<String, Series>,
    start: Option<Instant>,
    /// Temps du dernier échantillon, en secondes depuis le départ.
    now: f64,
    /// Les extrêmes ne comptent que les mesures postérieures à cette date (effacement).
    clear_at: Option<f64>,
}

impl History {
    pub fn push(&mut self, s: &live::Sample) {
        let t = match self.start {
            Some(st) => st.elapsed().as_secs_f64(),
            None => {
                self.start = Some(Instant::now());
                0.0
            }
        };
        self.push_at(t, s);
    }

    /// Même chose que `push`, à une date choisie (pour les tests).
    pub(crate) fn push_at(&mut self, t: f64, s: &live::Sample) {
        self.now = t;
        let vals: HashMap<&str, f32> = s.more.iter().filter(|r| r.value.is_finite()).map(|r| (r.key.as_str(), r.value)).collect();
        // Les séries connues reçoivent la valeur ou un trou à chaque échantillon.
        for key in &self.order {
            if let Some(se) = self.series.get_mut(key) {
                se.points.push_back((t, vals.get(key.as_str()).copied()));
            }
        }
        // Une mesure nouvelle crée sa série au moment où elle apparaît.
        for r in &s.more {
            if !r.value.is_finite() || self.series.contains_key(&r.key) {
                continue;
            }
            let mut points = VecDeque::new();
            points.push_back((t, Some(r.value)));
            self.series.insert(r.key.clone(), Series { group: r.group, name: r.name.clone(), unit: r.unit, points });
            self.order.push(r.key.clone());
        }
        // Borne : on jette ce qui a plus d'une heure.
        let limit = t - HOUR;
        for se in self.series.values_mut() {
            while se.points.front().is_some_and(|p| p.0 < limit) {
                se.points.pop_front();
            }
        }
    }

    /// Tableau des mesures, dans l'ordre d'apparition des séries.
    pub fn rows(&self) -> Vec<Row> {
        let t0 = self.now - HOUR;
        let mut out = Vec::new();
        for key in &self.order {
            let Some(se) = self.series.get(key) else { continue };
            let (mut min, mut max) = (f32::INFINITY, f32::NEG_INFINITY);
            let mut last: Option<f32> = None;
            let mut any = false;
            for &(t, v) in &se.points {
                if t < t0 {
                    continue;
                }
                if let Some(x) = v {
                    any = true;
                    last = Some(x);
                    if self.clear_at.is_none_or(|c| t >= c) {
                        min = min.min(x);
                        max = max.max(x);
                    }
                }
            }
            if !any {
                continue; // aucune valeur dans la dernière heure : pas de ligne inventée
            }
            if min == f32::INFINITY {
                // Extrêmes effacés et rien de nouveau depuis : on repart de la dernière valeur mesurée.
                if let Some(x) = last {
                    min = x;
                    max = x;
                }
            }
            let now = se.points.back().and_then(|p| p.1);
            out.push(Row { key: key.clone(), group: se.group, name: se.name.clone(), unit: se.unit, now, min, max });
        }
        out
    }

    /// Courbe d'une mesure sur la dernière heure, en `points` tranches (moyenne de chaque tranche).
    /// Une tranche sans mesure vaut None : les trous restent des trous.
    pub fn curve(&self, key: &str, points: usize) -> Vec<Option<f32>> {
        if points == 0 {
            return vec![];
        }
        let Some(se) = self.series.get(key) else { return vec![None; points] };
        let t0 = self.now - HOUR;
        let mut sums = vec![0f64; points];
        let mut counts = vec![0u32; points];
        for &(t, v) in &se.points {
            if t < t0 || t > self.now {
                continue;
            }
            if let Some(x) = v {
                let i = (((t - t0) / HOUR) * points as f64) as usize;
                let i = i.min(points - 1);
                sums[i] += x as f64;
                counts[i] += 1;
            }
        }
        (0..points).map(|i| (counts[i] > 0).then(|| (sums[i] / counts[i] as f64) as f32)).collect()
    }

    /// Repart les extrêmes de la valeur actuelle.
    pub fn clear_extremes(&mut self) {
        self.clear_at = Some(self.now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(key: &str, name: &str, value: f32) -> Reading {
        Reading { key: key.into(), group: "Processeur", name: name.into(), unit: "%", value }
    }

    fn sample(vals: &[(&str, &str, f32)]) -> live::Sample {
        live::Sample { more: vals.iter().map(|(k, n, v)| reading(k, n, *v)).collect(), ..Default::default() }
    }

    #[test]
    fn trous_extremes_et_borne_dune_heure() {
        let mut h = History::default();
        assert!(h.rows().is_empty());
        assert_eq!(h.curve("a", 4), vec![None; 4]);
        // a mesuré à 0, 1000 et 3000 ; trou à 2000 ; b seulement à 1000.
        h.push_at(0.0, &sample(&[("a", "A", 10.0)]));
        h.push_at(1000.0, &sample(&[("a", "A", 20.0), ("b", "B", 5.0)]));
        h.push_at(2000.0, &sample(&[]));
        h.push_at(3000.0, &sample(&[("a", "A", 40.0)]));
        let rows = h.rows();
        assert_eq!(rows.len(), 2, "ordre stable : a puis b");
        assert_eq!((rows[0].key.as_str(), rows[0].now, rows[0].min, rows[0].max), ("a", Some(40.0), 10.0, 40.0));
        assert_eq!((rows[1].key.as_str(), rows[1].now, rows[1].min, rows[1].max), ("b", None, 5.0, 5.0));
        // Courbe en 4 tranches d'une heure : la tranche 3 (1800–2700 s) est un trou.
        assert_eq!(h.curve("a", 4), vec![Some(10.0), Some(20.0), None, Some(40.0)]);
        assert_eq!(h.curve("inconnue", 3), vec![None; 3]);

        // Extrêmes effacés : on repart de la valeur en cours.
        h.clear_extremes();
        let rows = h.rows();
        assert_eq!((rows[0].min, rows[0].max), (40.0, 40.0));
        h.push_at(3001.0, &sample(&[("a", "A", 50.0)]));
        let rows = h.rows();
        assert_eq!((rows[0].min, rows[0].max, rows[0].now), (40.0, 50.0, Some(50.0)));

        // Une heure plus tard : les vieilles mesures sortent de la fenêtre.
        h.push_at(4000.0, &sample(&[("a", "A", 60.0)]));
        let rows = h.rows();
        let a = rows.iter().find(|r| r.key == "a").unwrap();
        assert_eq!((a.min, a.max, a.now), (40.0, 60.0, Some(60.0)));
        assert!(rows.iter().any(|r| r.key == "b"), "b (1000 s) est encore dans l'heure à 4000 s");
        h.push_at(4601.0, &sample(&[("a", "A", 70.0)]));
        let rows = h.rows();
        let a = rows.iter().find(|r| r.key == "a").unwrap();
        assert_eq!((a.min, a.max, a.now), (40.0, 70.0, Some(70.0)), "3000 s (40) est encore dans la fenêtre de 4601 s");
        assert!(!rows.iter().any(|r| r.key == "b"), "b n'a plus de valeur dans la dernière heure");
        // Tranches : 2800–3700 s (40 et 50 → 45), 3700–4601 s (60 et 70 → 65).
        assert_eq!(h.curve("a", 4), vec![None, None, Some(45.0), Some(65.0)]);
    }

    #[test]
    fn pousse_vraie_mesure_en_direct() {
        let mut l = live::Live::new();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let s = l.sample(false);
        let mut h = History::default();
        h.push(&s);
        let rows = h.rows();
        assert!(!rows.is_empty());
        for g in ["Processeur", "Mémoire", "Carte graphique", "Disques", "Réseau"] {
            assert!(rows.iter().any(|r| r.group == g), "groupe {g} présent");
        }
        // Toutes les valeurs affichées sont des nombres finis et la courbe n'invente rien.
        assert!(rows.iter().all(|r| r.min.is_finite() && r.max.is_finite() && r.now.is_none_or(|v| v.is_finite())));
        let c = h.curve("cpu.charge", 10);
        assert_eq!(c.len(), 10);
        assert_eq!(c[9], Some(s.cpu), "la mesure tombe dans la dernière tranche");
    }
}
