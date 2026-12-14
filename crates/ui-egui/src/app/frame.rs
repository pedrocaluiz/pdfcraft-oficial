use super::PdfCraftApp;

use craft::ui::runtime::frame::FrameInput;
use craft::ui::shell::embed;

impl PdfCraftApp {
    /// The app's part of [`eframe::App::raw_input_hook`], before egui reads the frame's input:
    /// the runtime hands over what it gathered since the last frame (the commands fired) and takes this frame's root values,
    /// command states and host. eframe calls the hook once per frame, before the first pass, so
    /// a second pass of the same frame runs on what this call set and fires nothing twice.
    pub(super) fn prepare_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.take_lookup_keys(ctx, raw);
        // The toolkit gives the undecorated window its caption back whenever it changes the window's flags (maximize,
        // restore, ...): take it off again before the frame is laid out.
        #[cfg(target_os = "windows")]
        if let Some(window_frame) = self.window_frame.as_mut() {
            window_frame();
        }
        // Preferences and the control channel only change `title_bar_choice`; the window follows on the
        // next frame. Asking the policy again when nothing changed would re-read the platform each frame.
        if self.applied_title_bar != Some(self.title_bar_choice) {
            self.applied_title_bar = Some(self.title_bar_choice);
            self.set_title_bar_choice(ctx, self.title_bar_choice);
        }
        self.control_before_input(ctx);
        let typing_refused = std::mem::take(&mut self.typing_refused);
        embed::before_input(ctx, |output| {
            for fired in &output.fired {
                // A key pressed with typing the field refused (⌘S right after Enter) goes with the refusal.
                if typing_refused && fired.source == craft::ui::runtime::commands::FireSource::Key {
                    continue;
                }
                self.run_fired(ctx, fired);
            }
            for declined in &output.declined {
                self.run_declined(declined);
            }
            self.sync_host_locale();
            let commands = crate::commands::catalog::command_input(self, ctx);
            FrameInput::new(self.root_env(ctx)).commands(commands).host(self.host.clone())
        });
        self.last_frame_active = self.active_ids().map(|(_, id)| id);
    }

    fn sync_host_locale(&mut self) {
        let Some(catalogs) = self.host.i18n() else { return };
        let language = crate::i18n::Lang::from_pref(&self.language);
        let date_language = self.session.date_language().unwrap_or(language.code());
        if self.host_date_language.as_deref() != Some(date_language) {
            catalogs.set_dates(craft_i18n::DateFormat::new(&craft_i18n::Region::from_tag(date_language)));
            self.host_date_language = Some(date_language.to_string());
        }
        let lang = catalogs.from_code(language.code()).unwrap_or(craft_i18n::Lang::EN);
        if self.host.lang() != lang {
            self.host = std::sync::Arc::new(self.host.with_lang(lang));
        }
    }
}

impl PdfCraftApp {
    /// Fork-only: ⌘T and ⌘D on selected page text translate it or look it up. They are taken from the
    /// frame's input before the runtime fires the catalog's commands, whose ⌘D is Document
    /// properties: with no selected text, a dialog, a menu or a text field, the keys go on as usual.
    fn take_lookup_keys(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.modal_open() || self.palette_open || ctx.egui_wants_keyboard_input() {
            return;
        }
        if self.active.and_then(|i| self.views.get(i)).and_then(|v| v.selected_text()).is_none_or(|t| t.trim().is_empty()) {
            return;
        }
        let kind_of = |event: &egui::Event| match event {
            egui::Event::Key { key, pressed: true, modifiers, .. } if modifiers.command && !modifiers.shift && !modifiers.alt => match key {
                egui::Key::T => Some(crate::lookup::LookupKind::Translate),
                egui::Key::D => Some(crate::lookup::LookupKind::Dictionary),
                _ => None,
            },
            _ => None,
        };
        let mut taken = None;
        raw.events.retain(|event| match kind_of(event) {
            Some(kind) => {
                taken = Some(kind);
                false
            }
            None => true,
        });
        if taken.is_some() {
            self.pending_lookup = taken;
        }
    }

    /// Fork-only: the lookup ⌘T or ⌘D asked for, under the selected words, and the open balloon.
    pub(super) fn lookup_frame(&mut self, ui: &mut egui::Ui) {
        if let Some(kind) = self.pending_lookup.take()
            && let Some(view) = self.active.and_then(|i| self.views.get(i))
            && let Some(text) = view.selected_text()
        {
            let at = view.session.lookup_anchor.or_else(|| ui.ctx().pointer_latest_pos()).unwrap_or_else(|| ui.ctx().content_rect().center());
            self.active_lookup = Some(crate::lookup::ActiveLookup::start(&text, kind, at));
        }
        let viewport = ui.ctx().content_rect();
        crate::lookup::render_balloon(ui, self, viewport);
    }
}
