//! État des outils IA locaux : WanGP (serveur MCP, port 7866),
//! Forge Neo (API, port 7861) et serveurs llama-server détectés sur ce PC.

use crate::http::{json, requete};
use crate::mesures::{Niveau, Outil};
use std::collections::HashMap;
use std::time::Duration;

const PORT_WANGP: u16 = 7866;
const CHEMIN_MCP: &str = "/mcp";
const PORT_FORGE: u16 = 7861;
const DELAI: Duration = Duration::from_millis(1500);

fn duree(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    if s >= 60 { format!("{} min {:02}", s / 60, s % 60) } else { format!("{s} s") }
}

// ---------------------------------------------------------------- Forge Neo
pub fn forge() -> Outil {
    let Some(r) = requete(PORT_FORGE, "GET", "/sdapi/v1/progress?skip_current_image=true", &[], None, DELAI)
    else {
        return Outil {
            niveau: Niveau::Arrete,
            detail: "API non joignable (conteneur arrêté ?)".into(),
            etat: "Arrêté".into(),
            ..Default::default()
        };
    };
    let Some(v) = json(&r.corps).filter(|_| r.statut == 200) else {
        return Outil {
            niveau: Niveau::Inactif,
            detail: format!("Démarrage en cours (réponse {})", r.statut),
            etat: "Démarrage".into(),
            ..Default::default()
        };
    };
    let p = v["progress"].as_f64().unwrap_or(0.0);
    let eta = v["eta_relative"].as_f64().unwrap_or(0.0);
    let st = &v["state"];
    let (pas, total) = (st["sampling_step"].as_u64().unwrap_or(0), st["sampling_steps"].as_u64().unwrap_or(0));
    let travaux = st["job_count"].as_i64().unwrap_or(0);
    if p > 0.0 || travaux > 0 {
        let mut detail = if total > 0 { format!("Étape {pas}/{total}") } else { "Génération".into() };
        if travaux > 1 {
            detail.push_str(&format!(" · {travaux} images dans le lot"));
        }
        Outil {
            niveau: Niveau::Actif,
            progression: Some(p as f32),
            detail,
            etat: if eta > 0.0 { format!("En cours · reste ~{}", duree(eta)) } else { "En cours".into() },
            ..Default::default()
        }
    } else {
        Outil {
            niveau: Niveau::Inactif,
            detail: "Prêt · aucune génération".into(),
            etat: "En attente".into(),
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------- llama-server (mode routeur)
/// Serveur trouvé parmi les processus (voir mesures::detecter_llm).
#[derive(Clone)]
pub struct Serveur {
    pub port: u16,
    pub dossier: String,
    /// Mémoire du serveur et de ses processus enfants.
    pub ram: u64,
}

#[derive(Clone)]
pub struct Llm {
    pub port: u16,
    pub nom: String,
    /// Mode routeur : le modèle peut être déchargé. Sinon, affichage seul.
    pub routeur: bool,
    /// Variantes en mémoire (chargées ou en cours de chargement).
    pub charges: Vec<String>,
    /// Une de ces variantes est encore en cours de chargement.
    pub chargement: bool,
    /// Une requête est-elle en cours ? None si le serveur ne le dit pas (chargement, par exemple).
    pub occupe: Option<bool>,
    pub ram: u64,
}

impl Llm {
    /// Un modèle est en mémoire, et le moniteur peut le décharger.
    pub fn dechargeable(&self) -> bool {
        self.routeur && !self.charges.is_empty()
    }
}

/// Début commun des identifiants, par segments : le nom du modèle sans ses suffixes de variante.
fn nom_commun(ids: &[&str]) -> String {
    let mut ids = ids.iter().map(|id| id.rsplit(['/', '\\']).next().unwrap_or(id).split('-').collect::<Vec<_>>());
    let Some(mut commun) = ids.next() else { return String::new() };
    for id in ids {
        let n = commun.iter().zip(&id).take_while(|(a, b)| a == b).count();
        commun.truncate(n);
    }
    commun.join("-")
}

/// Variantes en mémoire d'après `GET /models` ; None si ce n'est pas un routeur llama-server.
fn variantes_chargees(v: &serde_json::Value) -> Option<Vec<String>> {
    let etats: Vec<(&str, &str)> = v["data"]
        .as_array()?
        .iter()
        .filter_map(|m| Some((m["id"].as_str()?, m["status"]["value"].as_str()?)))
        .collect();
    if etats.is_empty() {
        return None;
    }
    Some(etats.into_iter().filter(|(_, etat)| *etat != "unloaded").map(|(id, _)| id.to_string()).collect())
}

fn modeles(port: u16) -> Option<serde_json::Value> {
    json(&requete(port, "GET", "/models", &[], None, DELAI).filter(|r| r.statut == 200)?.corps)
}

fn requete_en_cours(v: &serde_json::Value) -> Option<bool> {
    let slots = v.as_array()?.iter().map(|s| s["is_processing"].as_bool()).collect::<Option<Vec<_>>>()?;
    Some(slots.contains(&true))
}

/// État d'un serveur détecté ; None s'il ne répond pas.
pub fn lire_llm(s: &Serveur) -> Option<Llm> {
    let port = s.port;
    let v = modeles(port)?;
    let ids: Vec<&str> = v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str()).collect();
    let nom = [nom_commun(&ids), s.dossier.clone()]
        .into_iter()
        .find(|n| !n.is_empty())
        .unwrap_or_else(|| format!("llama-server :{port}"));
    let slots = |chemin: &str| requete_en_cours(&json(&requete(port, "GET", chemin, &[], None, DELAI)?.corps)?);
    let chargement = v["data"].as_array().into_iter().flatten().any(|m| m["status"]["value"] == "loading");
    let (routeur, charges, occupe) = match variantes_chargees(&v) {
        Some(charges) if chargement => (true, charges, None),
        Some(charges) => {
            // autoload=false : cette lecture ne doit jamais provoquer le chargement du modèle.
            let occupe = charges
                .iter()
                .map(|id| slots(&format!("/slots?model={id}&autoload=false")))
                .collect::<Option<Vec<_>>>()
                .map(|o| o.contains(&true));
            (true, charges, occupe)
        }
        None => (false, ids.iter().map(|id| id.to_string()).collect(), slots("/slots")),
    };
    Some(Llm { port, nom, routeur, charges, chargement, occupe, ram: s.ram })
}

/// Décharge toutes les variantes en mémoire d'un routeur, sans arrêter celui-ci.
pub fn decharger(port: u16) -> Result<(), String> {
    let charges = modeles(port).and_then(|v| variantes_chargees(&v)).ok_or(format!("Serveur LLM :{port} injoignable"))?;
    for id in charges {
        let corps = serde_json::json!({ "model": id }).to_string();
        let r = requete(port, "POST", "/models/unload", &[("Content-Type", "application/json")], Some(&corps), Duration::from_secs(15));
        if !r.is_some_and(|r| r.statut == 200) {
            return Err(format!("Échec du déchargement de {id} (serveur :{port})"));
        }
    }
    Ok(())
}

/// Le serveur n'a plus aucun modèle en mémoire.
pub fn est_vide(port: u16) -> bool {
    modeles(port).and_then(|v| variantes_chargees(&v)).is_some_and(|c| c.is_empty())
}

/// Variante à charger : la dernière utilisée si elle existe encore, sinon l'identifiant le plus court.
fn choisir_variante(ids: &[&str], derniere: Option<&str>) -> Option<String> {
    let connue = derniere.filter(|d| ids.contains(d));
    connue.or(ids.iter().min_by_key(|id| id.len()).copied()).map(String::from)
}

/// Demande le chargement d'un modèle et rend la variante demandée, sans attendre la fin.
/// None si une variante est déjà en mémoire.
pub fn demander_chargement(port: u16) -> Result<Option<String>, String> {
    let v = modeles(port).ok_or(format!("Échec : serveur LLM :{port} injoignable"))?;
    if variantes_chargees(&v).is_some_and(|c| !c.is_empty()) {
        return Ok(None);
    }
    let ids: Vec<&str> = v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str()).collect();
    let id = choisir_variante(&ids, derniere_variante(port).as_deref()).ok_or(format!("Échec : aucun modèle sur le serveur :{port}"))?;
    let corps = serde_json::json!({ "model": id }).to_string();
    let r = requete(port, "POST", "/models/load", &[("Content-Type", "application/json")], Some(&corps), Duration::from_secs(15));
    // 400 : une question vient de lancer le même chargement
    if r.is_some_and(|r| r.statut == 200 || r.statut == 400) { Ok(Some(id)) } else { Err(format!("Échec du chargement de {id}")) }
}

/// État d'une variante : « loading », « loaded », « unloaded »… ; None si le serveur ne répond pas.
pub fn etat_variante(port: u16, id: &str) -> Option<String> {
    let v = modeles(port)?;
    let m = v["data"].as_array()?.iter().find(|m| m["id"] == id)?;
    m["status"]["value"].as_str().map(String::from)
}

/// Fichier « variantes-llm.txt » à côté du .exe : une ligne « port variante » par serveur.
fn fichier_variantes() -> Option<std::path::PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("variantes-llm.txt"))
}

fn lire_variantes() -> HashMap<u16, String> {
    let texte = fichier_variantes().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    texte.lines().filter_map(|l| l.split_once(' ')).filter_map(|(p, id)| Some((p.parse().ok()?, id.trim().into()))).collect()
}

fn derniere_variante(port: u16) -> Option<String> {
    lire_variantes().remove(&port)
}

/// Retient la dernière variante chargée de chaque routeur ; n'écrit que si elle a changé.
pub fn memoriser_variantes(llm: &[Llm]) {
    let mut connues = lire_variantes();
    let avant = connues.clone();
    for l in llm.iter().filter(|l| l.routeur && !l.chargement) {
        if let Some(id) = l.charges.first() {
            connues.insert(l.port, id.clone());
        }
    }
    if connues != avant {
        if let Some(f) = fichier_variantes() {
            let _ = std::fs::write(f, connues.iter().map(|(p, id)| format!("{p} {id}\n")).collect::<String>());
        }
    }
}

/// Garde automatique : un seul serveur garde un modèle en mémoire. Les serveurs sont désignés par leur port.
#[derive(Default)]
pub struct Garde {
    /// Serveur vu seul chargé avant que d'autres ne le rejoignent.
    premier: Option<u16>,
    /// Relevés consécutifs sans requête, pour chaque serveur à décharger.
    calme: HashMap<u16, u32>,
    /// Dernier choix vu, et modèles déjà chargés à ce moment-là : ils sont en cours de déchargement.
    choix_vu: Option<u16>,
    restants: Vec<u16>,
}

impl Garde {
    /// Choix à retenir : si le modèle choisi n'est plus en mémoire et qu'un autre vient de se charger
    /// (question posée dans une autre application), c'est cet autre qui devient le choix.
    pub fn suivre(&mut self, llm: &[Llm], choisi: Option<u16>, chargement: bool) -> Option<u16> {
        let charges: Vec<u16> = llm.iter().filter(|l| l.dechargeable()).map(|l| l.port).collect();
        let port = choisi?;
        if chargement || self.choix_vu != choisi {
            self.choix_vu = choisi;
            self.restants = charges;
        } else if charges.contains(&port) {
            self.restants.clear();
        } else {
            self.restants.retain(|p| charges.contains(p));
            if let Some(autre) = charges.into_iter().find(|p| !self.restants.contains(p)) {
                self.choix_vu = Some(autre);
            }
        }
        self.choix_vu
    }

    /// Serveurs à décharger maintenant. Attend deux relevés sans requête, et s'abstient
    /// si l'activité ou l'ordre de chargement est inconnu.
    pub fn a_decharger(&mut self, llm: &[Llm], choisi: Option<u16>) -> Vec<u16> {
        let charges: Vec<&Llm> = llm.iter().filter(|l| l.dechargeable()).collect();
        let present = |p: &u16| charges.iter().any(|l| l.port == *p);
        self.premier = self.premier.filter(present);
        if charges.len() < 2 {
            self.premier = charges.first().map(|l| l.port);
            self.calme.clear();
            return vec![];
        }
        let Some(garder) = choisi.filter(present).or(self.premier) else { return vec![] };
        let mut cibles = vec![];
        for l in charges.iter().filter(|l| l.port != garder) {
            let n = self.calme.entry(l.port).or_default();
            *n = if l.occupe == Some(false) { *n + 1 } else { 0 };
            if *n >= 2 {
                *n = 0;
                cibles.push(l.port);
            }
        }
        cibles
    }
}

// ---------------------------------------------------------------- WanGP
// Même appel que C:\docker\ai-stack\scripts\lancer-forge-neo.ps1 : POST JSON-RPC
// direct (sans session), outil wangp_session, action list_queue en résumé.
const APPEL_FILE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"wangp_session","arguments":{"action":"list_queue","arguments":{"summary_only":true}}}}"#;

fn appel_file() -> Option<crate::http::Reponse> {
    requete(
        PORT_WANGP,
        "POST",
        CHEMIN_MCP,
        &[("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")],
        Some(APPEL_FILE),
        DELAI,
    )
}

/// Cherche « "cle": nombre » dans le texte brut (y compris dans du JSON échappé).
fn nombre_apres(texte: &str, cle: &str) -> Option<usize> {
    let debut = texte.find(cle)? + cle.len();
    let reste = &texte[debut..];
    let reste = reste.trim_start_matches(|c: char| c == '\\' || c == '"' || c == ':' || c.is_whitespace());
    let chiffres: String = reste.chars().take_while(|c| c.is_ascii_digit()).collect();
    chiffres.parse().ok()
}

#[derive(Default)]
pub struct WanGP;

impl WanGP {
    /// (tâches en cours, tâches en attente), ou None si la file n'est pas lisible.
    fn file_attente(&mut self) -> Option<(usize, usize)> {
        let r = appel_file()?;
        Some((nombre_apres(&r.corps, "running_count")?, nombre_apres(&r.corps, "queued_count")?))
    }

    pub fn lire(&mut self, processus_lance: bool, gpu: Option<f32>) -> Outil {
        let mut o = Outil::default();
        if !processus_lance {
            o.niveau = Niveau::Arrete;
            o.detail = "Non lancé".into();
            o.etat = "Arrêté".into();
            return o;
        }
        let file = self.file_attente();
        let calcul = gpu.unwrap_or(0.0) >= 30.0;
        let mut d = Vec::new();
        match file {
            Some((0, 0)) => d.push("file vide".to_string()),
            Some((c, a)) => d.push(format!("en cours : {c} · en attente : {a}")),
            None => d.push("file non lisible (serveur MCP :7866)".into()),
        }
        if let Some(g) = gpu {
            d.push(format!("GPU {g:.0} %"));
        }
        o.file = file.map(|(c, a)| c + a);
        o.niveau = if calcul || file.is_some_and(|(c, _)| c > 0) { Niveau::Actif } else { Niveau::Inactif };
        o.detail = d.join(" · ");
        o.etat = if o.niveau == Niveau::Actif { "En cours".into() } else { "En attente".into() };
        o
    }
}

/// Réponse brute du serveur MCP de WanGP (mode --diagnostic).
pub fn diagnostic_wangp() -> String {
    match appel_file() {
        None => "WanGP MCP :7866 : pas de réponse (WanGP arrêté ?)\n".into(),
        Some(r) => format!(
            "--- WanGP list_queue : statut {}\n{}\n{}\n",
            r.statut,
            r.entetes,
            r.corps.chars().take(4000).collect::<String>()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compteurs_file() {
        let brut = r#"{"result":{"content":[{"type":"text","text":"{\"running_count\": 1, \"queued_count\":2}"}]}}"#;
        assert_eq!(nombre_apres(brut, "running_count"), Some(1));
        assert_eq!(nombre_apres(brut, "queued_count"), Some(2));
        assert_eq!(nombre_apres(r#"{"running_count":0,"queued_count":0}"#, "queued_count"), Some(0));
        assert_eq!(nombre_apres("rien", "queued_count"), None);
    }

    #[test]
    fn lecture_routeur() {
        let v = json(r#"{"data":[{"id":"a","status":{"value":"unloaded"}},{"id":"b","status":{"value":"loaded"}},{"id":"c","status":{"value":"loading"}}]}"#).unwrap();
        assert_eq!(variantes_chargees(&v), Some(vec!["b".to_string(), "c".to_string()]));
        // Autre logiciel sur ce port : pas un routeur
        assert_eq!(variantes_chargees(&json(r#"{"data":[{"id":"a"}]}"#).unwrap()), None);
        assert_eq!(requete_en_cours(&json(r#"[{"is_processing":false},{"is_processing":true}]"#).unwrap()), Some(true));
        assert_eq!(requete_en_cours(&json(r#"[{"is_processing":false}]"#).unwrap()), Some(false));
        assert_eq!(requete_en_cours(&json(r#"{"error":{"code":400}}"#).unwrap()), None);
        assert_eq!(nom_commun(&["gemma-4-libre", "gemma-4-libre-rapide", "gemma-4-libre-vision"]), "gemma-4-libre");
        assert_eq!(nom_commun(&[r"C:\modeles\essai.gguf"]), "essai.gguf");
        assert_eq!(nom_commun(&["gemma-4", "qwen4"]), "");
        assert_eq!(nom_commun(&[]), "");
    }

    #[test]
    fn variante_a_charger() {
        let ids = ["m-vision", "m", "m-rapide"];
        assert_eq!(choisir_variante(&ids, Some("m-rapide")).as_deref(), Some("m-rapide"));
        assert_eq!(choisir_variante(&ids, Some("disparue")).as_deref(), Some("m"));
        assert_eq!(choisir_variante(&ids, None).as_deref(), Some("m"));
        assert_eq!(choisir_variante(&[], None), None);
        // Le fichier garde la dernière variante vue chargée, pas celle qui se charge encore
        let l = |id: &str, chargement| Llm { port: 9, nom: "m".into(), routeur: true, charges: vec![id.into()], chargement, occupe: None, ram: 0 };
        memoriser_variantes(&[l("m-vision", false)]);
        memoriser_variantes(&[l("m", true)]);
        assert_eq!(derniere_variante(9).as_deref(), Some("m-vision"));
    }

    #[test]
    fn choix_suit_le_modele_utilise() {
        let etat = |a: bool, b: bool| [(1, a), (2, b)].map(|(port, charge)| Llm {
            port, nom: "m".into(), routeur: true, charges: if charge { vec!["m".into()] } else { vec![] },
            chargement: false, occupe: Some(false), ram: 0,
        });
        // 1 activé et chargé, puis déchargé au profit de 2 par une autre application
        let mut g = Garde::default();
        assert_eq!(g.suivre(&etat(true, false), Some(1), false), Some(1));
        assert_eq!(g.suivre(&etat(false, false), Some(1), false), Some(1), "rien d'autre en mémoire");
        assert_eq!(g.suivre(&etat(false, true), Some(1), false), Some(2));
        // 1 revient sans être choisi : la garde le décharge, et garde le modèle utilisé
        assert_eq!(g.suivre(&etat(true, true), Some(2), false), Some(2));
        assert!(g.a_decharger(&etat(true, true), Some(2)).is_empty());
        assert_eq!(g.a_decharger(&etat(true, true), Some(2)), [1]);
        // Les deux chargés un moment, puis seulement 2 : il devient le choix
        let mut g = Garde::default();
        for (e, attendu) in [(etat(true, false), 1), (etat(true, true), 1), (etat(false, true), 2)] {
            assert_eq!(g.suivre(&e, Some(1), false), Some(attendu));
        }
        // Activer 1 : 2 est encore en mémoire, le choix ne bouge pas
        let mut g = Garde::default();
        for (e, chargement) in [(etat(false, true), true), (etat(false, true), true), (etat(false, false), true), (etat(true, false), false)] {
            assert_eq!(g.suivre(&e, Some(1), chargement), Some(1));
        }
        // Activer 1 pendant que WanGP génère : 2 se décharge, 1 attend ; si 2 est rappelé ensuite, il devient le choix
        let mut g = Garde::default();
        for (e, attendu) in [(etat(false, true), 1), (etat(false, true), 1), (etat(false, false), 1), (etat(false, true), 2)] {
            assert_eq!(g.suivre(&e, Some(1), false), Some(attendu));
        }
        assert_eq!(Garde::default().suivre(&etat(false, true), None, false), None);
    }

    #[test]
    fn garde_automatique() {
        let s = |port, charge: bool, occupe| Llm {
            port, nom: String::new(), routeur: true, occupe, chargement: false, ram: 0,
            charges: if charge { vec!["m".into()] } else { vec![] },
        };
        let libre = Some(false);
        let deux = [s(1, true, libre), s(2, true, libre)];
        let second_seul = [s(1, false, libre), s(2, true, libre)];
        let rien: Vec<u16> = vec![];

        // Sans choix : le second chargé part, après deux relevés calmes
        let mut g = Garde::default();
        assert_eq!(g.a_decharger(&second_seul, None), rien);
        assert_eq!(g.a_decharger(&deux, None), rien);
        assert_eq!(g.a_decharger(&deux, None), [1]);

        // Le choix l'emporte sur l'ordre de chargement
        g.a_decharger(&second_seul, Some(1));
        assert_eq!(g.a_decharger(&deux, Some(1)), rien);
        assert_eq!(g.a_decharger(&deux, Some(1)), [2]);

        // Réponse en cours ou activité inconnue : on attend, et le décompte repart de zéro
        let mut g = Garde::default();
        for occupe in [Some(true), None, libre, Some(true), libre] {
            assert_eq!(g.a_decharger(&[s(1, true, libre), s(2, true, occupe)], Some(1)), rien);
        }
        assert_eq!(g.a_decharger(&deux, Some(1)), [2]);

        // Trois serveurs : seul le choisi reste ; un serveur hors mode routeur n'est jamais visé
        let mut g = Garde::default();
        let trois = [s(1, true, libre), s(2, true, libre), s(3, true, libre), Llm { routeur: false, ..s(4, true, libre) }];
        g.a_decharger(&trois, Some(2));
        assert_eq!(g.a_decharger(&trois, Some(2)), [1, 3]);

        // Deux modèles déjà chargés au lancement, sans choix : ordre inconnu, on ne touche à rien
        let mut g = Garde::default();
        for _ in 0..5 {
            assert_eq!(g.a_decharger(&deux, None), rien);
        }
    }
}
