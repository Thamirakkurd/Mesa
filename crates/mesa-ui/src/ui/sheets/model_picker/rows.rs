//! Model rows shared by the Select model list and the All models page.

use mesa_proto::{resolve_grouped_slug, GroupedHarnessModel, HarnessId};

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
}

/// One provider or harness with its model rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickGroup {
    pub label: String,
    pub rows: Vec<PickRow>,
}

fn flat_rows(models: &[String], provider_id: &str, selection: &ModelSelection) -> Vec<PickRow> {
    models
        .iter()
        .map(|model| PickRow {
            provider: provider_id.to_owned(),
            slug: model.clone(),
            label: model.clone(),
            sub: String::new(),
            selected: selection.provider_id == provider_id && selection.model_id == *model,
        })
        .collect()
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
    }];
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
            .unwrap_or("high");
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
                flat_rows(&group.models, &group.provider_id, &selection)
            } else {
                harness_rows(&grouped, &group.provider_id, &selection)
            };
            let label = match &group.tag {
                Some(tag) => format!("{} ({tag})", group.label),
                None => group.label.clone(),
            };
            PickGroup { label, rows }
        })
        .collect()
}

/// At most `limit` rows across all groups, the selected one first, each
/// row's sub-line falling back to the name of its provider.
pub fn short_list(groups: Vec<PickGroup>, limit: usize) -> Vec<PickRow> {
    let mut flat = Vec::new();
    for group in groups {
        for mut row in group.rows {
            if row.sub.is_empty() {
                row.sub = group.label.clone();
            }
            flat.push(row);
        }
    }
    // Stable: the selected row moves to the front, the rest keep their order.
    flat.sort_by_key(|row| !row.selected);
    flat.truncate(limit);
    flat
}

#[cfg(test)]
mod tests {
    use super::{short_list, PickGroup, PickRow};

    fn row(slug: &str, selected: bool) -> PickRow {
        PickRow {
            provider: "p".to_owned(),
            slug: slug.to_owned(),
            label: slug.to_owned(),
            sub: String::new(),
            selected,
        }
    }

    #[test]
    fn short_list_puts_the_selected_row_first_and_caps_the_list() {
        let groups = vec![PickGroup {
            label: "Anthropic".to_owned(),
            rows: vec![
                row("a", false),
                row("b", false),
                row("c", true),
                row("d", false),
            ],
        }];
        let list = short_list(groups, 3);
        let slugs: Vec<&str> = list.iter().map(|row| row.slug.as_str()).collect();
        assert_eq!(slugs, ["c", "a", "b"]);
        assert!(list.iter().all(|row| row.sub == "Anthropic"));
    }
}
