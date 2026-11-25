//! Fork-only: in-app lookups of the selected text, a Google Translate translation into Portuguese
//! or a Dicio definition, shown in a balloon next to the selection (⌘T / ⌘D or the selection
//! bar's buttons). The query runs on a background thread; the balloon polls it each frame.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{Color32, CornerRadius, Id, Margin, Order, Pos2, Rect, Ui};

use crate::PdfCraftApp;

/// What a lookup asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookupKind {
    Translate,
    Dictionary,
}

impl LookupKind {
    fn title(self) -> &'static str {
        match self {
            Self::Translate => "Google Tradutor",
            Self::Dictionary => "Dicionário",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Translate => "🌐",
            Self::Dictionary => "📖",
        }
    }

    /// The page the balloon's browser button opens.
    fn web_url(self, query: &str) -> String {
        match self {
            Self::Translate => format!("https://translate.google.com/?sl=auto&tl=pt&text={}", url_encode(query)),
            Self::Dictionary => format!("https://www.dicio.com.br/pesquisa.php?q={}", url_encode(query)),
        }
    }
}

/// Where a lookup stands.
#[derive(Clone, Debug)]
pub enum LookupStatus {
    Loading,
    Ready(LookupResult),
    Error(String),
}

/// What a finished lookup found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LookupResult {
    pub title: String,
    pub text: String,
    pub source_lang: Option<String>,
    pub definitions: Vec<String>,
}

/// The lookup whose balloon is open.
pub struct ActiveLookup {
    pub query: String,
    pub kind: LookupKind,
    pub status: LookupStatus,
    pub screen_pos: Pos2,
    copied: bool,
    frames_alive: u32,
    receiver: Option<Receiver<Result<LookupResult, String>>>,
}

impl ActiveLookup {
    /// Starts `kind` for `query` on a background thread, its balloon at `screen_pos`.
    pub fn start(query: &str, kind: LookupKind, screen_pos: Pos2) -> Self {
        let query = query.trim().to_string();
        let (sender, receiver) = channel();
        let q = query.clone();
        std::thread::spawn(move || {
            // The balloon may have closed meanwhile; nobody waits for the answer then.
            let _ = sender.send(perform_fetch(kind, &q));
        });
        Self { query, kind, status: LookupStatus::Loading, screen_pos, copied: false, frames_alive: 0, receiver: Some(receiver) }
    }

    /// Takes the background answer once it arrived. Whether the status changed.
    fn poll(&mut self) -> bool {
        let Some(rx) = &self.receiver else { return false };
        let status = match rx.try_recv() {
            Ok(Ok(found)) => LookupStatus::Ready(found),
            Ok(Err(err)) => LookupStatus::Error(err),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => LookupStatus::Error("Consulta cancelada".into()),
        };
        self.status = status;
        self.receiver = None;
        true
    }
}

/// Percent-encodes `input` for a query string (spaces as `+`).
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(char::from(b)),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn perform_fetch(kind: LookupKind, query: &str) -> Result<LookupResult, String> {
    match kind {
        LookupKind::Translate => fetch_google_translate(query),
        // A single word tries the Portuguese dictionary first, then Google's definitions.
        LookupKind::Dictionary => match (!query.contains(' ')).then(|| fetch_dicio(query)) {
            Some(Ok(found)) => Ok(found),
            _ => fetch_google_translate(query),
        },
    }
}

#[cfg(target_arch = "wasm32")]
fn perform_fetch(_kind: LookupKind, _query: &str) -> Result<LookupResult, String> {
    Err("Consultas não funcionam no navegador".into())
}

/// An HTTP agent that trusts the system's certificates.
#[cfg(not(target_arch = "wasm32"))]
fn agent() -> ureq::Agent {
    let native = rustls_native_certs::load_native_certs();
    let certs: Vec<ureq::tls::Certificate<'static>> =
        native.certs.into_iter().map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned()).collect();
    let tls = if certs.is_empty() {
        ureq::tls::TlsConfig::builder().build()
    } else {
        ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::new_with_certs(&certs)).build()
    };
    ureq::Agent::config_builder().timeout_global(Some(std::time::Duration::from_secs(10))).tls_config(tls).build().new_agent()
}

#[cfg(not(target_arch = "wasm32"))]
fn get(url: &str) -> Result<String, String> {
    let mut resp = agent().get(url).header("User-Agent", "Mozilla/5.0").call().map_err(|e| format!("Falha de conexão: {e}"))?;
    resp.body_mut().with_config().limit(1 << 20).read_to_string().map_err(|e| e.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_google_translate(query: &str) -> Result<LookupResult, String> {
    let url = format!("https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl=pt&dt=t&dt=bd&dt=md&q={}", url_encode(query));
    parse_google_translate(&get(&url)?)
}

/// Reads Google Translate's `translate_a/single` answer: the translation, the detected language
/// and up to three definitions per part of speech (else synonyms).
fn parse_google_translate(body: &str) -> Result<LookupResult, String> {
    let val: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let parts = val.get(0).and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or_default();
    let text: String = parts.iter().filter_map(|item| item.get(0).and_then(|v| v.as_str())).collect();
    if text.is_empty() {
        return Err("Nenhuma tradução encontrada".into());
    }
    let source_lang = val.get(2).and_then(|v| v.as_str()).map(str::to_string);
    let tagged = |pos: &str, d: &str| if pos.is_empty() { d.to_string() } else { format!("[{pos}] {d}") };
    let mut definitions = Vec::new();
    for group in val.get(12).and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or_default() {
        let pos = group.get(0).and_then(|v| v.as_str()).unwrap_or("");
        for entry in group.get(1).and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or_default().iter().take(3) {
            if let Some(d) = entry.get(0).and_then(|v| v.as_str()) {
                definitions.push(tagged(pos, d));
            }
        }
    }
    if definitions.is_empty() {
        for group in val.get(1).and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or_default() {
            let pos = group.get(0).and_then(|v| v.as_str()).unwrap_or("");
            let words: Vec<&str> =
                group.get(1).and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or_default().iter().filter_map(|t| t.as_str()).take(4).collect();
            if !words.is_empty() {
                definitions.push(tagged(pos, &words.join(", ")));
            }
        }
    }
    Ok(LookupResult { title: "Google Tradutor (PT-BR)".into(), text, source_lang, definitions })
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_dicio(word: &str) -> Result<LookupResult, String> {
    parse_dicio(&get(&format!("https://www.dicio.com.br/pesquisa.php?q={}", url_encode(word)))?)
}

/// Reads the first meaning (`class="significado…"`) of a Dicio page.
fn parse_dicio(html: &str) -> Result<LookupResult, String> {
    let start = html.find("class=\"significado").ok_or("Definição não encontrada no Dicio")?;
    let rest = html.get(start..).unwrap_or_default();
    let open = rest.find('>').ok_or("Formato inesperado")?;
    let body = rest.get(open + 1..).unwrap_or_default();
    let end = body.find("</p>").ok_or("Formato inesperado")?;
    let text = strip_html_tags(body.get(..end).unwrap_or_default());
    if text.is_empty() {
        return Err("Definição vazia".into());
    }
    Ok(LookupResult { title: "Definição (Dicio)".into(), text, source_lang: Some("pt".into()), definitions: Vec::new() })
}

/// The text of an HTML snippet, tags dropped and whitespace collapsed.
fn strip_html_tags(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut inside = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                inside = true;
                result.push(' ');
            }
            '>' => inside = false,
            _ if !inside => result.push(ch),
            _ => {}
        }
    }
    result.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn lang_name(code: &str) -> &str {
    match code {
        "en" => "Inglês",
        "es" => "Espanhol",
        "fr" => "Francês",
        "de" => "Alemão",
        "it" => "Italiano",
        "pt" => "Português",
        "ja" => "Japonês",
        "zh" | "zh-CN" => "Chinês",
        "ru" => "Russo",
        _ => code,
    }
}

/// Draws the open lookup's balloon inside `viewport`; Escape, ✕ or a click elsewhere closes it.
pub fn render_balloon(ui: &mut Ui, app: &mut PdfCraftApp, viewport: Rect) {
    let Some(active) = app.active_lookup.as_mut() else { return };
    if active.poll() {
        ui.ctx().request_repaint();
    }
    if active.receiver.is_some() {
        // Keep polling while the answer is on its way.
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
    active.frames_alive = active.frames_alive.saturating_add(1);
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.active_lookup = None;
        return;
    }
    let rect_id = Id::unique("selection-lookup-balloon-rect");
    let previous = ui.ctx().data(|d| d.get_temp::<Rect>(rect_id));
    let clicked_outside = ui.input(|i| {
        (i.pointer.button_pressed(egui::PointerButton::Primary) || i.pointer.button_pressed(egui::PointerButton::Secondary))
            && i.pointer.interact_pos().is_some_and(|pos| previous.is_some_and(|rect| !rect.contains(pos)))
    });
    if active.frames_alive > 1 && clicked_outside {
        app.active_lookup = None;
        return;
    }

    let width = 360.0f32;
    let x = active.screen_pos.x.clamp(viewport.left() + 10.0, (viewport.right() - width - 10.0).max(viewport.left() + 10.0));
    let y = if active.screen_pos.y + 260.0 < viewport.bottom() {
        active.screen_pos.y + 12.0
    } else {
        (active.screen_pos.y - 250.0).max(viewport.top() + 10.0)
    };
    let (mut close, mut copy, mut browse) = (false, None, false);
    let area = egui::Area::new(Id::unique("selection-lookup-card")).order(Order::Foreground).fixed_pos(Pos2::new(x, y)).show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(14)).show(ui, |ui| {
            ui.set_width(width);
            ui.horizontal(|ui| {
                let title = match &active.status {
                    LookupStatus::Ready(found) => found.title.as_str(),
                    _ => active.kind.title(),
                };
                ui.label(egui::RichText::new(format!("{} {title}", active.kind.icon())).strong().size(13.0));
                if let LookupStatus::Ready(found) = &active.status
                    && let Some(lang) = &found.source_lang
                {
                    ui.label(egui::RichText::new(format!("{} ➔ PT", lang_name(lang))).size(11.0).color(Color32::from_rgb(24, 128, 56)));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("✕").on_hover_text("Fechar (Esc)").clicked() {
                        close = true;
                    }
                    if ui.button("🌐").on_hover_text("Abrir no navegador").clicked() {
                        browse = true;
                    }
                    if let LookupStatus::Ready(found) = &active.status
                        && ui.button(if active.copied { "✓ Copiado" } else { "📋 Copiar" }).clicked()
                    {
                        copy = Some(found.text.clone());
                    }
                });
            });
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            match &active.status {
                LookupStatus::Loading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(egui::RichText::new("Consultando…").italics());
                    });
                }
                LookupStatus::Ready(found) => {
                    egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                        ui.label(egui::RichText::new(&found.text).size(13.5));
                        if !found.definitions.is_empty() {
                            ui.add_space(8.0);
                            ui.label(egui::RichText::new("Definições / Significados:").size(12.0).strong());
                            for def in &found.definitions {
                                ui.label(egui::RichText::new(format!("• {def}")).size(12.0));
                            }
                        }
                    });
                }
                LookupStatus::Error(err) => {
                    ui.label(egui::RichText::new("Não foi possível carregar a resposta.").color(Color32::from_rgb(217, 48, 37)));
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(err).size(11.0));
                    ui.add_space(8.0);
                    if ui.button("🌐 Abrir no navegador").clicked() {
                        browse = true;
                    }
                }
            }
        });
    });
    ui.ctx().data_mut(|d| d.insert_temp(rect_id, area.response.rect));
    if browse {
        let url = active.kind.web_url(&active.query);
        app.open_url(&url);
        close = true;
    }
    if let Some(text) = copy {
        ui.ctx().copy_text(text);
        if let Some(active) = app.active_lookup.as_mut() {
            active.copied = true;
        }
    }
    if close {
        app.active_lookup = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_encode_escapes_everything_but_unreserved() {
        assert_eq!(url_encode("hello world"), "hello+world");
        assert_eq!(url_encode("maçã"), "ma%C3%A7%C3%A3");
        assert_eq!(url_encode("a & b = c"), "a+%26+b+%3D+c");
    }

    #[test]
    fn strip_html_tags_keeps_the_text() {
        assert_eq!(
            strip_html_tags("<p class=\"significado\">Significado de <b>exemplo</b>: <span>modelo</span>.</p>"),
            "Significado de exemplo : modelo ."
        );
    }

    #[test]
    fn parses_a_dicio_meaning() {
        let html = "<html><p class=\"significado textonovo\"><span>Casa</span> lugar onde se mora.</p></html>";
        assert_eq!(parse_dicio(html).map(|r| r.text), Ok("Casa lugar onde se mora.".to_string()));
        assert!(parse_dicio("<html>nada</html>").is_err());
        // A truncated page is an error, not a panic.
        assert!(parse_dicio("<p class=\"significado").is_err());
    }

    #[test]
    fn parses_a_google_translation() {
        let body =
            r#"[[["casa","house",null,null,1]],null,"en",null,null,null,null,null,null,null,null,null,[["substantivo",[["um edifício","x"]]]]]"#;
        let found = parse_google_translate(body).unwrap();
        assert_eq!((found.text.as_str(), found.source_lang.as_deref()), ("casa", Some("en")));
        assert_eq!(found.definitions, vec!["[substantivo] um edifício".to_string()]);
        assert!(parse_google_translate("[]").is_err());
        assert!(parse_google_translate("not json").is_err());
    }

    #[test]
    fn the_browser_link_follows_the_kind() {
        assert_eq!(LookupKind::Dictionary.web_url("casa"), "https://www.dicio.com.br/pesquisa.php?q=casa");
        assert!(LookupKind::Translate.web_url("a b").ends_with("text=a+b"));
    }
}
