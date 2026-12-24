//! Model rows shared by the Select model list and the All models page.

use mesa_proto::{
    arrange, can_arrange, resolve_grouped_slug, GroupedHarnessModel, HarnessId, NamedModel,
    ProviderInfo, Shelf,
};

use crate::model::{AppModel, ModelSelection};

/// One selectable model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickRow {
    pub provider: String,
    pub slug: String,
    pub label: String,
    /// Muted second line: what the model is for, or its provider.
    pub sub: String,
    pub selected: bool,
    /// Everything but the newest is folded away in a long list.
    pub shelf: Shelf,
}

/// One provider or harness with its model rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickGroup {
    pub provider_id: String,
    pub label: String,
    pub rows: Vec<PickRow>,
}

/// Compact model-count label (`1 model`, `8 models`).
pub fn model_count_label(count: usize) -> String {
    if count == 1 {
        "1 model".to_owned()
    } else {
        format!("{count} models")
    }
}

fn flat_rows(
    models: &[String],
    provider_id: &str,
    names: &[(String, String)],
    selection: &ModelSelection,
) -> Vec<PickRow> {
    let is_selected = |id: &str| selection.provider_id == provider_id && selection.model_id == id;
    if !can_arrange(provider_id, models) {
        let row = |model: &String| PickRow {
            provider: provider_id.to_owned(),
            slug: model.clone(),
            label: model.clone(),
            sub: String::new(),
            selected: is_selected(model),
            shelf: Shelf::Newest,
        };
        return models.iter().map(row).collect();
    }
    let row = |model: NamedModel| PickRow {
        provider: provider_id.to_owned(),
        selected: is_selected(&model.id),
        slug: model.id,
        label: model.name,
        sub: model.note.to_owned(),
        shelf: model.shelf,
    };
    let mut rows: Vec<PickRow> = arrange(provider_id, models, names)
        .into_iter()
        .map(row)
        .collect();
    // The chosen one is always in sight.
    if let Some(at) = rows.iter().position(|row| row.selected) {
        let mut chosen = rows.remove(at);
        chosen.shelf = Shelf::Newest;
        rows.insert(0, chosen);
    }
    rows
}

/// The single `Default` row plus one clean row per discovered base model.
fn harness_rows(
    models: &[GroupedHarnessModel],
    provider_id: &str,
    selection: &ModelSelection,
) -> Vec<PickRow> {
    let owned = selection.provider_id == provider_id;
    let mut rows = vec![PickRow {
        provider: provider_id.to_owned(),
        slug: "default".to_owned(),
        label: "Default".to_owned(),
        sub: String::new(),
        selected: owned && matches!(selection.model_id.trim(), "" | "default"),
        shelf: Shelf::Newest,
    }];
    // OpenAI's own start is low or medium, and more takes much more of the plan.
    let first_level = match HarnessId::parse(provider_id) {
        Some(HarnessId::Codex) => "medium",
        _ => "high",
    };
    rows.extend(models.iter().map(|group| {
        let duplicate = models
            .iter()
            .filter(|other| other.base_slug != group.base_slug)
            .any(|other| other.display_name == group.display_name);
        let current = group
            .variants
            .iter()
            .find(|variant| variant.slug == selection.model_id)
            .map(|variant| variant.level.as_str())
            .unwrap_or(first_level);
        PickRow {
            provider: provider_id.to_owned(),
            slug: resolve_grouped_slug(group, current),
            label: group.display_name.clone(),
            sub: if duplicate {
                group.base_slug.clone()
            } else {
                String::new()
            },
            selected: owned
                && group
                    .variants
                    .iter()
                    .any(|variant| variant.slug == selection.model_id),
            shelf: Shelf::Newest,
        }
    }));
    rows
}

/// Every usable provider and harness with its rows. A harness with
/// discovered models shows one clean base-model row each, never a row per
/// thinking level.
pub fn pick_groups(app: &AppModel) -> Vec<PickGroup> {
    let selection = app.selection.clone();
    app.model_options()
        .into_iter()
        .map(|group| {
            let grouped = HarnessId::parse(&group.provider_id)
                .map(|id| app.grouped_harness_models(id))
                .unwrap_or_default();
            let rows = if grouped.is_empty() {
                let of_group = |info: &&ProviderInfo| info.config.provider_id == group.provider_id;
                let info = app.providers.iter().find(of_group);
                let names = info.map_or(&[][..], |info| &info.model_names);
                flat_rows(&group.models, &group.provider_id, names, &selection)
            } else {
                harness_rows(&grouped, &group.provider_id, &selection)
            };
            let label = match &group.tag {
                Some(tag) => format!("{} ({tag})", group.label),
                None => group.label.clone(),
            };
            PickGroup {
                provider_id: group.provider_id,
                label,
                rows,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chosen_model_is_in_sight_even_if_it_is_old() {
        let models = ["gemini-4-argon", "gemini-3.8-flash", "gemini-3.6-flash"];
        let models = models.map(str::to_owned);
        let chosen = ModelSelection {
            provider_id: "gemini".to_owned(),
            model_id: "gemini-3.6-flash".to_owned(),
        };
        let rows = flat_rows(&models, "gemini", &[], &chosen);
        let shown = rows.iter().map(|row| (row.label.as_str(), row.selected));
        assert_eq!(
            shown.collect::<Vec<_>>(),
            [
                ("Gemini 3.6 Flash", true),
                ("Gemini 4 Argon", false),
                ("Gemini 3.8 Flash", false)
            ]
        );
        assert!(rows.iter().all(|row| row.shelf == Shelf::Newest));
        // Another service may use the same words for something else.
        let rows = flat_rows(&models, "custom", &[], &chosen);
        assert_eq!(rows[0].label, "gemini-4-argon");
    }

    #[test]
    fn model_count_label_pluralizes_cleanly() {
        assert_eq!(model_count_label(0), "0 models");
        assert_eq!(model_count_label(1), "1 model");
        assert_eq!(model_count_label(8), "8 models");
    }
}
