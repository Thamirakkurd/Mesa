//! How Mesa hears: one choice for the chat and the assistant, and what belongs to it.

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, VOICE_ENGINE_PHONE, VOICE_ENGINE_SPEECH, VOICE_ENGINE_TINYASR, VOICE_ENGINE_WHISPER,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::{ActionRow, FieldLabel, Group, Row, RowEnd, SwitchRow};
use crate::ui::menu::storage::FreeStorage;
use crate::ui::sheets::assistant_sheet::update_settings;

/// The choice in a few words.
pub fn voice_input_summary(app: &AppModel) -> String {
    let state = &app.assistant;
    let engine = match app.voice_engine.as_str() {
        VOICE_ENGINE_WHISPER => "Whisper".to_owned(),
        VOICE_ENGINE_TINYASR => match app.voice_tinyasr_lang.trim() {
            "" | "auto" if !app.voice_tinyasr_model.is_empty() => {
                format!(
                    "TinyASR · {}",
                    app.voice_tinyasr_model.trim_end_matches(".tzf")
                )
            }
            "" | "auto" => "TinyASR".to_owned(),
            lang => format!("TinyASR · {lang}"),
        },
        VOICE_ENGINE_PHONE if state.speech_npu && !state.npu_paused => {
            "On this phone, on the NPU".to_owned()
        }
        VOICE_ENGINE_PHONE => "On this phone".to_owned(),
        _ => "Android Speech".to_owned(),
    };
    let own = app.voice_engine != VOICE_ENGINE_WHISPER
        && app.voice_engine != VOICE_ENGINE_TINYASR
        && state.voice_known
        && state.settings.only_my_voice;
    match own {
        true => format!("{engine} · only my voice"),
        false => engine,
    }
}

/// The page itself. Settings and the assistant show the same one.
#[component]
pub fn VoiceInput(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let engine = mesa_proto::normalize_voice_engine(&model.voice_engine);
    let choices = [
        (
            VOICE_ENGINE_PHONE,
            "On this phone",
            "English · works offline · shows words while you speak",
        ),
        (
            VOICE_ENGINE_TINYASR,
            "TinyASR",
            "75 languages · works offline · ~35 MB packs · shows words while you speak",
        ),
        (
            VOICE_ENGINE_SPEECH,
            "Android Speech",
            "Many languages · from your phone's maker or Google",
        ),
        (
            VOICE_ENGINE_WHISPER,
            "Whisper",
            "Many languages · works offline · slower",
        ),
    ];
    let phone = engine == VOICE_ENGINE_PHONE;
    let notice = model.notice.clone().filter(|note| note.scope == "voice");
    // Android Speech only works inside of Mesa.
    let elsewhere = engine == VOICE_ENGINE_SPEECH && state.speech_installed;
    rsx! {
        div { class: "voice-options",
            if state.lesson > 0 {
                VoiceLesson { app }
            }
            FieldLabel { text: "For the chat and the assistant".to_owned() }
            Group {
                for (id, label, about) in choices {
                    Row {
                        key: "{id}",
                        label: label.to_owned(),
                        sub: about.to_owned(),
                        end: if engine == id { RowEnd::Check } else { RowEnd::None },
                        on_tap: move |_| app.write().set_voice_engine(id),
                    }
                }
            }
            if elsewhere {
                p { class: "menu-note",
                    "Android Speech cannot listen while another app is open. There, the assistant uses the model on this phone."
                }
            }
            if engine == VOICE_ENGINE_TINYASR {
                FreeStorage { app }
                TinyAsrModels { app }
            }
            if engine == VOICE_ENGINE_WHISPER {
                FreeStorage { app }
                WhisperModels { app }
            }
            if phone || elsewhere {
                PhoneSpeech { app }
            }
            if state.speech_installed
                && state.lesson == 0
                && engine != VOICE_ENGINE_WHISPER
                && engine != VOICE_ENGINE_TINYASR
            {
                FieldLabel { text: "Whom Mesa listens to".to_owned() }
                Group {
                    OnlyMyVoice { app }
                }
            }
            if let Some(note) = notice {
                p { class: if note.ok { "status-badge ok" } else { "field-warn" }, "{note.text}" }
            }
        }
    }
}

/// The English model on this phone: what is downloaded, and how fast it is.
#[component]
fn PhoneSpeech(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let (cpu, npu, testing) = (
        state.speech_installed,
        state.speech_npu,
        state.speech_testing,
    );
    let locked = state.voice_on || state.speech_busy || testing;
    let pack = move |npu: bool, remove: bool| {
        bridge::send_body(ClientBody::AssistantSpeechPack { npu, remove });
    };
    let speed = match () {
        () if testing => "Listening to a sample on both…".to_owned(),
        () if !state.speech_report.is_empty() => state.speech_report.clone(),
        () if state.status.running => "Stop the assistant to compare them.".to_owned(),
        () => "Plays a sample to both, without the microphone. Lower times are faster.".to_owned(),
    };
    let fetch_or_remove = |there: bool| if there { "Remove" } else { "Download" };
    let test = if testing { "Cancel" } else { "Test" };
    rsx! {
        FieldLabel { text: "Model on this phone".to_owned() }
        if !(cpu && npu) {
            FreeStorage { app }
        }
        if state.speech_busy && !state.speech_note.is_empty() {
            p { class: "menu-note", role: "status", "{state.speech_note}" }
        }
        Group {
            ActionRow {
                label: "Nemotron English",
                sub: match (cpu, npu) {
                    (false, _) => "464 MB to download".to_owned(),
                    (true, false) => "Downloaded · runs on the processor".to_owned(),
                    (true, true) => "Downloaded · also steps in if the NPU does not start".to_owned(),
                },
                action: fetch_or_remove(cpu),
                disabled: locked || npu,
                on_tap: move |()| pack(false, cpu),
            }
            if cpu {
                ActionRow {
                    label: "Faster on the NPU",
                    sub: match (npu, state.npu_paused) {
                        (false, _) => "473 MB to download · for Snapdragon phones".to_owned(),
                        (true, false) => "On".to_owned(),
                        (true, true) => "Paused: the processor was faster, or the NPU failed. Compare them to try again.".to_owned(),
                    },
                    action: fetch_or_remove(npu),
                    disabled: locked,
                    on_tap: move |()| pack(true, npu),
                }
            }
            if npu && !state.speech_newest {
                ActionRow {
                    label: "A faster version",
                    sub: "Shows words twice as often and is just as accurate. 422 MB to download. Yours stays until you delete it.".to_owned(),
                    action: "Download",
                    disabled: locked,
                    on_tap: move |()| pack(true, false),
                }
            }
            if npu && state.speech_newest && state.speech_older {
                ActionRow {
                    label: "The version before",
                    sub: "473 MB, no longer used".to_owned(),
                    action: "Delete",
                    disabled: locked,
                    on_tap: move |()| bridge::send_body(ClientBody::RemoveOlderSpeech),
                }
            }
            if cpu && npu {
                ActionRow {
                    label: "Compare NPU and processor",
                    sub: speed,
                    action: test,
                    disabled: !testing && (locked || state.status.running),
                    on_tap: move |()| bridge::send_body(ClientBody::TestAssistantNpu { cancel: testing }),
                }
            }
        }
        if state.voice_on {
            p { class: "menu-note", "Mute the microphone to change the downloads." }
        }
    }
}

/// The sentence to read aloud now, while Mesa learns a voice.
#[component]
fn VoiceLesson(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    rsx! {
        section { class: "assistant-hearing",
            strong { "Read this aloud · {state.lesson} of {state.lessons}" }
            p { class: "assistant-lesson", "“{state.lesson_sentence}”" }
            span { role: "status", "{state.lesson_note}" }
            if !state.draft_speech.is_empty() {
                p { class: "assistant-caption", "I hear: {state.draft_speech}" }
            }
            button {
                r#type: "button",
                class: "btn",
                onclick: move |_| bridge::send_body(ClientBody::TeachVoice { cancel: true }),
                "Cancel"
            }
        }
    }
}

/// Listening to nobody but the owner, once Mesa knows how that sounds.
#[component]
fn OnlyMyVoice(app: Signal<AppModel>) -> Element {
    let model = app.read();
    let state = &model.assistant;
    let locked = state.speech_busy || state.speech_testing || state.saving;
    let teach = move |()| bridge::send_body(ClientBody::TeachVoice { cancel: false });
    // What Mesa downloads for it, or why that failed, stands where it was asked for.
    let about = |usual: &str| match state.lesson_note.as_str() {
        "" => usual.to_owned(),
        note => note.to_owned(),
    };
    rsx! {
        if state.voice_known {
            SwitchRow {
                label: "Only my voice".to_owned(),
                sub: "Other people, TV and music are ignored. “Stop” works for everyone.".to_owned(),
                on: state.settings.only_my_voice,
                on_toggle: move |_| {
                    update_settings(app, |s| s.only_my_voice = !s.only_my_voice);
                },
            }
            ActionRow {
                label: "My voice",
                sub: about("Learned on this phone, and stays on it."),
                action: "Teach again",
                disabled: locked,
                on_tap: teach,
            }
        } else {
            ActionRow {
                label: "Only my voice",
                sub: about("Ignore everyone else. Mesa has to learn your voice first."),
                action: "Teach",
                disabled: locked,
                on_tap: teach,
            }
        }
    }
}

/// The Whisper models inside of Ubuntu.
#[component]
fn WhisperModels(app: Signal<AppModel>) -> Element {
    let available = app.read().voice_whisper_available;
    let installing = app.read().voice_whisper_installing;
    let selected_model = {
        let raw = app.read().voice_whisper_model.clone();
        if raw.trim().is_empty() {
            "base".to_owned()
        } else {
            raw
        }
    };
    let installed_models = app.read().voice_whisper_installed_models.clone();
    let models = [
        ("tiny", "Tiny", "~77 MB · fastest multilingual"),
        ("tiny.en", "Tiny (English)", "~75 MB · fastest English"),
        ("base", "Base", "~148 MB · balanced"),
        ("small-q5_1", "Small Q5_1", "~190 MB · fast + accurate"),
        ("small", "Small", "~488 MB · high accuracy"),
        (
            "large-v3-turbo-q5_0",
            "Large v3 Turbo Q5_0",
            "~574 MB · best multilingual",
        ),
    ];
    let mut custom_stt_url = use_signal(String::new);
    let selected_installed = installed_models.iter().any(|item| item == &selected_model);
    let selected_label = models
        .iter()
        .find(|(id, _, _)| *id == selected_model)
        .map_or(selected_model.as_str(), |(_, label, _)| *label);
    let install_id = selected_model.clone();
    let custom_installed_stt: Vec<String> = installed_models
        .iter()
        .filter(|id| !models.iter().any(|(preset, _, _)| preset == &id.as_str()))
        .cloned()
        .collect();
    rsx! {
        FieldLabel { text: "Whisper models".to_owned() }
        Group {
            for (id, label, desc) in models {
                {
                    let id_owned = id.to_owned();
                    let id_del = id.to_owned();
                    let is_selected = selected_model == id;
                    let is_installed = installed_models.iter().any(|item| item == id);
                    let sub = if is_installed && is_selected {
                        format!("{desc} · selected")
                    } else if is_installed {
                        format!("{desc} · installed")
                    } else {
                        format!("{desc} · not downloaded")
                    };
                    rsx! {
                        div { key: "{id}", class: "voice-choice",
                            Row {
                                label: label.to_owned(),
                                sub,
                                end: if is_selected { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| {
                                    bridge::send_body(ClientBody::SetWhisperModel {
                                        model: id_owned.clone(),
                                    });
                                },
                            }
                            if is_installed {
                                div { class: "row",
                                    button {
                                        class: "btn ghost",
                                        r#type: "button",
                                        onclick: move |_| bridge::send_body(
                                            ClientBody::DeleteWhisperModel {
                                                model: id_del.clone(),
                                            },
                                        ),
                                        "Remove"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for custom in custom_installed_stt {
                {
                    let id_pick = custom.clone();
                    let id_del = custom.clone();
                    let is_selected = selected_model == custom;
                    rsx! {
                        div { key: "stt-{custom}",
                            Row {
                                label: custom.clone(),
                                sub: if is_selected {
                                    "Custom model · active".to_owned()
                                } else {
                                    "Custom model · installed".to_owned()
                                },
                                end: if is_selected { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| bridge::send_body(
                                    ClientBody::SetWhisperModel {
                                        model: id_pick.clone(),
                                    },
                                ),
                            }
                            div { class: "row",
                                button {
                                    class: "btn ghost",
                                    r#type: "button",
                                    onclick: move |_| bridge::send_body(
                                        ClientBody::DeleteWhisperModel {
                                            model: id_del.clone(),
                                        },
                                    ),
                                    "Remove"
                                }
                            }
                        }
                    }
                }
            }
        }
        if !available || !selected_installed {
            div { class: "row",
                button {
                    class: "btn primary",
                    r#type: "button",
                    disabled: installing,
                    onclick: move |_| bridge::send_body(ClientBody::InstallWhisperModel {
                        model: install_id.clone(),
                    }),
                    if installing {
                        "Downloading…"
                    } else {
                        "Download {selected_label}"
                    }
                }
                if installing {
                    span { class: "status-badge", "Installing" }
                }
            }
            p { class: "menu-note",
                "Builds whisper-cli + persistent whisper-server (once) and downloads \
                 the selected SHA-256 verified model inside the Ubuntu guest."
            }
        }
        div { class: "field",
            label { r#for: "custom-stt-url", "Custom Whisper GGML .bin URL" }
            input {
                id: "custom-stt-url",
                r#type: "text",
                value: "{custom_stt_url}",
                placeholder: "https://huggingface.co/.../ggml-model.bin",
                oninput: move |e| custom_stt_url.set(e.value()),
            }
        }
        div { class: "row",
            button {
                class: "btn ghost",
                r#type: "button",
                disabled: installing || custom_stt_url.read().trim().is_empty(),
                onclick: move |_| {
                    let url = custom_stt_url.read().trim().to_owned();
                    if !url.is_empty() {
                        bridge::send_body(ClientBody::InstallWhisperCustomUrl { url });
                        custom_stt_url.set(String::new());
                    }
                },
                "Install custom STT model"
            }
        }
    }
}

/// On-device TinyASR `.tzf` language packs and custom URL installer.
#[component]
fn TinyAsrModels(app: Signal<AppModel>) -> Element {
    let installing = app.read().voice_tinyasr_installing;
    let note = app.read().voice_tinyasr_note.clone();
    let selected_model = app.read().voice_tinyasr_model.clone();
    let selected_lang = app.read().voice_tinyasr_lang.clone();
    let installed_models = app.read().voice_tinyasr_installed_models.clone();
    let presets = [
        ("ku", "ku.tzf", "Kurdish (Sorani & Kurmanji)", "~35 MB"),
        (
            "en-ru-uk",
            "en-ru-uk.tzf",
            "English / Russian / Ukrainian",
            "~32 MB",
        ),
        (
            "en-es-it-pt",
            "en-es-it-pt.tzf",
            "English / Spanish / Italian / Portuguese",
            "~31 MB",
        ),
        ("ar", "ar.tzf", "Arabic", "~30 MB"),
        ("fa", "fa.tzf", "Persian (Farsi)", "~34 MB"),
        ("fr-de", "fr-de.tzf", "French / German", "~31 MB"),
        ("tr-az", "tr-az.tzf", "Turkish / Azerbaijani", "~30 MB"),
        (
            "hi-mr-ur",
            "hi-mr-ur.tzf",
            "Hindi / Marathi / Urdu",
            "~30 MB",
        ),
        ("zh", "zh.tzf", "Chinese", "~36 MB"),
        ("ja", "ja.tzf", "Japanese", "~37 MB"),
        ("ko", "ko.tzf", "Korean", "~36 MB"),
    ];
    let mut custom_url = use_signal(String::new);
    let active_langs: Vec<String> = installed_models
        .iter()
        .find(|(name, _)| name == &selected_model)
        .map(|(_, langs)| langs.clone())
        .unwrap_or_default();
    let custom_installed: Vec<(String, Vec<String>)> = installed_models
        .iter()
        .filter(|(name, _)| !presets.iter().any(|(_, file, _, _)| *file == name))
        .cloned()
        .collect();
    rsx! {
        if installing && !note.is_empty() {
            p { class: "menu-note", role: "status", "{note}" }
        }
        if active_langs.len() > 1 {
            FieldLabel { text: "Language / script".to_owned() }
            Group {
                Row {
                    label: "Auto (detect)".to_owned(),
                    sub: format!("Automatically choose among {}", active_langs.join(", ")),
                    end: if selected_lang.is_empty() || selected_lang.eq_ignore_ascii_case("auto") {
                        RowEnd::Check
                    } else {
                        RowEnd::None
                    },
                    on_tap: move |_| {
                        bridge::send_body(ClientBody::SetTinyAsrLang {
                            lang: "auto".to_owned(),
                        });
                    },
                }
                for lang in active_langs {
                    {
                        let lang_pick = lang.clone();
                        let is_active = selected_lang.eq_ignore_ascii_case(&lang);
                        rsx! {
                            Row {
                                key: "tinyasr-lang-{lang}",
                                label: lang.clone(),
                                sub: if is_active {
                                    "Fixed language · fastest".to_owned()
                                } else {
                                    "Tap to lock recognition to this language".to_owned()
                                },
                                end: if is_active { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| {
                                    bridge::send_body(ClientBody::SetTinyAsrLang {
                                        lang: lang_pick.clone(),
                                    });
                                },
                            }
                        }
                    }
                }
            }
        }
        FieldLabel { text: "TinyASR language packs".to_owned() }
        Group {
            for (id, filename, label, size) in presets {
                {
                    let installed_entry = installed_models
                        .iter()
                        .find(|(name, _)| name == filename);
                    let id_install = id.to_owned();
                    let file_pick = filename.to_owned();
                    let file_del = filename.to_owned();
                    let is_selected = selected_model == filename;
                    if let Some((_, langs)) = installed_entry {
                        let lang_info = if langs.is_empty() {
                            size.to_owned()
                        } else {
                            langs.join(", ")
                        };
                        let sub = if is_selected {
                            format!("{lang_info} · selected")
                        } else {
                            format!("{lang_info} · installed")
                        };
                        rsx! {
                            div { key: "tinyasr-{id}", class: "voice-choice",
                                Row {
                                    label: label.to_owned(),
                                    sub,
                                    end: if is_selected { RowEnd::Check } else { RowEnd::None },
                                    on_tap: move |_| {
                                        bridge::send_body(ClientBody::SetTinyAsrModel {
                                            model: file_pick.clone(),
                                        });
                                    },
                                }
                                div { class: "row",
                                    button {
                                        class: "btn ghost",
                                        r#type: "button",
                                        disabled: installing,
                                        onclick: move |_| bridge::send_body(
                                            ClientBody::DeleteTinyAsrModel {
                                                model: file_del.clone(),
                                            },
                                        ),
                                        "Remove"
                                    }
                                }
                            }
                        }
                    } else {
                        let sub = format!("{size} to download · runs on this phone");
                        let action = if installing { "…" } else { "Download" };
                        rsx! {
                            div { key: "tinyasr-{id}",
                                ActionRow {
                                    label: label,
                                    sub: sub,
                                    action: action,
                                    disabled: installing,
                                    on_tap: move |()| {
                                        bridge::send_body(ClientBody::InstallTinyAsrModel {
                                            model: id_install.clone(),
                                        });
                                    },
                                }
                            }
                        }
                    }
                }
            }
            for (custom, langs) in custom_installed {
                {
                    let file_pick = custom.clone();
                    let file_del = custom.clone();
                    let is_selected = selected_model == custom;
                    let lang_info = if langs.is_empty() {
                        "Custom TinyASR model".to_owned()
                    } else {
                        langs.join(", ")
                    };
                    let sub = if is_selected {
                        format!("{lang_info} · active")
                    } else {
                        format!("{lang_info} · installed")
                    };
                    rsx! {
                        div { key: "tinyasr-custom-{custom}", class: "voice-choice",
                            Row {
                                label: custom.clone(),
                                sub,
                                end: if is_selected { RowEnd::Check } else { RowEnd::None },
                                on_tap: move |_| {
                                    bridge::send_body(ClientBody::SetTinyAsrModel {
                                        model: file_pick.clone(),
                                    });
                                },
                            }
                            div { class: "row",
                                button {
                                    class: "btn ghost",
                                    r#type: "button",
                                    disabled: installing,
                                    onclick: move |_| bridge::send_body(
                                        ClientBody::DeleteTinyAsrModel {
                                            model: file_del.clone(),
                                        },
                                    ),
                                    "Remove"
                                }
                            }
                        }
                    }
                }
            }
        }
        p { class: "menu-note",
            "Runs natively on your phone's CPU with no Ubuntu guest needed. Downloads Silero VAD (~2 MB) automatically once."
        }
        div { class: "row",
            button {
                class: "btn primary",
                r#type: "button",
                disabled: installing,
                onclick: move |_| bridge::send_body(ClientBody::ImportTinyAsrModel),
                if installing {
                    "Importing…"
                } else {
                    "Import downloaded .tzf / .tzf.gz file"
                }
            }
        }
        div { class: "field",
            label { r#for: "custom-tinyasr-url", "Custom TinyASR .tzf.gz or .tzf URL" }
            input {
                id: "custom-tinyasr-url",
                r#type: "text",
                value: "{custom_url}",
                placeholder: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/ku.tzf.gz",
                oninput: move |e| custom_url.set(e.value()),
            }
        }
        div { class: "row",
            button {
                class: "btn ghost",
                r#type: "button",
                disabled: installing || custom_url.read().trim().is_empty(),
                onclick: move |_| {
                    let url = custom_url.read().trim().to_owned();
                    if !url.is_empty() {
                        bridge::send_body(ClientBody::InstallTinyAsrCustomUrl { url });
                        custom_url.set(String::new());
                    }
                },
                "Install custom TinyASR model"
            }
        }
    }
}
