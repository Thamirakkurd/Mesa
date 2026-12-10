//! Pure planning helpers for Table Mode roundtables.
//!
//! Round 1 dispatches the prompt to every seat in parallel so no seat can
//! anchor on another. Round 2 (optional) shows each seat the other seats'
//! anonymized answers; the Chair then synthesizes consensus, trade-offs and
//! a recommendation. Everything here is deterministic and I/O-free so the
//! actor in `session::table_ops` can drive runs off these helpers.

pub use mesa_proto::seat_label;
pub use mesa_proto::{TABLE_MAX_SEATS, TABLE_MIN_SEATS};

use mesa_proto::{TableSeatRef, TableSeatStatus, TableSeatSummary};

/// Cap on one answer quoted into a Round 2 or Chair prompt (8 KiB).
const ANSWER_PROMPT_CAP: usize = 8 * 1024;

/// One seat planned for Round 1 fan-out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatPlan {
    pub seat_index: u32,
    pub label: String,
    pub provider_id: String,
    pub model_id: String,
}

/// Plan the Round 1 fan-out: one blind seat per requested reference.
pub fn plan_seats(seats: &[TableSeatRef]) -> Vec<SeatPlan> {
    seats
        .iter()
        .enumerate()
        .map(|(index, seat)| SeatPlan {
            seat_index: index as u32,
            label: seat_label(index as u32),
            provider_id: seat.provider_id.trim().to_owned(),
            model_id: seat.model_id.trim().to_owned(),
        })
        .collect()
}

/// One seat answer fed into a later prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatAnswer {
    pub seat_index: u32,
    pub content: String,
}

/// Whether Round 2 should run: only when enabled and at least two seats
/// produced a non-empty Round 1 answer worth critiquing.
pub fn should_run_round2(cross_critique: bool, answers: &[SeatAnswer]) -> bool {
    cross_critique
        && answers
            .iter()
            .filter(|answer| !answer.content.trim().is_empty())
            .count()
            >= 2
}

/// True when every seat reached a terminal state.
pub fn all_seats_terminal(seats: &[TableSeatSummary]) -> bool {
    !seats.is_empty()
        && seats.iter().all(|seat| {
            matches!(
                seat.status,
                TableSeatStatus::Completed | TableSeatStatus::Failed | TableSeatStatus::Cancelled
            )
        })
}

/// Truncate on a char boundary so quoted answers stay prompt-sized.
fn bounded(text: &str, cap: usize) -> String {
    let text = text.trim();
    if text.len() <= cap {
        return text.to_owned();
    }
    let mut end = cap;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Round 2 prompt for one seat: every *other* seat's answer under its real
/// `Seat A/B…` label (the same labels the Chair prompt and stored rows
/// use, so critiques reference the seats the Chair sees). The seat's own
/// answer is never included, and labels carry no model identity.
pub fn round2_prompt(prompt: &str, own_index: u32, answers: &[SeatAnswer]) -> String {
    let mut ordered: Vec<&SeatAnswer> = answers
        .iter()
        .filter(|answer| answer.seat_index != own_index && !answer.content.trim().is_empty())
        .collect();
    ordered.sort_by_key(|answer| answer.seat_index);
    let mut text = format!(
        "You are at a roundtable debating the question below. Other seats \
         answered independently; their answers are anonymized as Seat A, \
         Seat B, and so on. Critique only: name flaws, edge cases and \
         disagreements, and say what each answer missed or got wrong. Do \
         not rewrite a full answer of your own.\n\nQuestion:\n{prompt}\n"
    );
    for answer in ordered {
        text.push_str(&format!(
            "\n--- {} ---\n{}\n",
            seat_label(answer.seat_index),
            bounded(&answer.content, ANSWER_PROMPT_CAP)
        ));
    }
    text
}

/// Chair prompt: synthesize consensus, unresolved trade-offs and a concrete
/// recommendation from the Round 1 takes plus any Round 2 critiques.
pub fn chair_prompt(prompt: &str, round1: &[SeatAnswer], round2: &[SeatAnswer]) -> String {
    let mut text = format!(
        "You are the Chair of a roundtable. Distil the seats' answers to \
         the question below into one synthesis with three headed sections: \
         `Consensus` (what the seats agree on), `Unresolved trade-offs` \
         (genuine disagreements and their costs) and `Recommendation` (a \
         concrete spec or decision the user can act on). Be specific; do \
         not just summarise each seat in turn.\n\nQuestion:\n{prompt}\n"
    );
    append_answers(&mut text, "Round 1 answers", round1);
    append_answers(&mut text, "Round 2 critiques", round2);
    text
}

/// Append one labelled answer section to a prompt under construction.
fn append_answers(text: &mut String, heading: &str, answers: &[SeatAnswer]) {
    let mut ordered: Vec<&SeatAnswer> = answers
        .iter()
        .filter(|answer| !answer.content.trim().is_empty())
        .collect();
    if ordered.is_empty() {
        return;
    }
    ordered.sort_by_key(|answer| answer.seat_index);
    text.push_str(&format!("\n{heading}\n"));
    for answer in ordered {
        text.push_str(&format!(
            "\n--- {} ---\n{}\n",
            seat_label(answer.seat_index),
            bounded(&answer.content, ANSWER_PROMPT_CAP)
        ));
    }
}

/// Deterministic synthesis used when the Chair model cannot run.
pub fn fallback_synthesis(answers: &[SeatAnswer]) -> String {
    let mut ordered: Vec<&SeatAnswer> = answers
        .iter()
        .filter(|answer| !answer.content.trim().is_empty())
        .collect();
    ordered.sort_by_key(|answer| answer.seat_index);
    let mut text = String::from(
        "The Chair could not run, so the seats' Round 1 answers are shown \
         verbatim below.\n",
    );
    for answer in ordered {
        text.push_str(&format!(
            "\n## {}\n\n{}\n",
            seat_label(answer.seat_index),
            answer.content.trim()
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use mesa_proto::{TableSeatRef, TableStart};

    use super::{
        all_seats_terminal, chair_prompt, fallback_synthesis, plan_seats, round2_prompt,
        should_run_round2, SeatAnswer,
    };

    fn seats(count: usize) -> Vec<TableSeatRef> {
        (0..count)
            .map(|index| TableSeatRef {
                provider_id: "cli-agy".to_owned(),
                model_id: format!("model-{index}"),
            })
            .collect()
    }

    fn start(count: usize) -> TableStart {
        TableStart {
            seats: seats(count),
            chair: TableSeatRef {
                provider_id: "cli-claude".to_owned(),
                model_id: "sonnet".to_owned(),
            },
            prompt: "How should the parser handle malformed input?".to_owned(),
            read_only_ctx: true,
            cross_critique: true,
        }
    }

    fn answer(index: u32, content: &str) -> SeatAnswer {
        SeatAnswer {
            seat_index: index,
            content: content.to_owned(),
        }
    }

    #[test]
    fn fan_out_plans_one_blind_seat_per_reference() {
        let plans = plan_seats(&seats(3));
        assert_eq!(plans.len(), 3);
        assert_eq!(plans[0].label, "Seat A");
        assert_eq!(plans[1].label, "Seat B");
        assert_eq!(plans[2].model_id, "model-2");
        assert_eq!(plans[2].seat_index, 2);
    }

    #[test]
    fn seat_count_is_validated_to_two_through_five() {
        assert!(start(1).validate().is_err());
        assert!(start(6).validate().is_err());
        assert!(start(2).validate().is_ok());
        assert!(start(5).validate().is_ok());
        let mut blank_chair = start(2);
        blank_chair.chair.provider_id = "  ".to_owned();
        assert!(blank_chair.validate().is_err());
        let mut blank_prompt = start(2);
        blank_prompt.prompt = "   ".to_owned();
        assert!(blank_prompt.validate().is_err());
        let mut blank_seat = start(2);
        blank_seat.seats[0].provider_id = String::new();
        assert!(blank_seat.validate().is_err());
    }

    #[test]
    fn round2_anonymization_excludes_the_seats_own_answer() {
        let answers = vec![
            answer(0, "MY-OWN-ANSWER"),
            answer(1, "other one says reject"),
            answer(2, "other two says tolerate"),
        ];
        let prompt = round2_prompt("Question?", 0, &answers);
        assert!(!prompt.contains("MY-OWN-ANSWER"));
        assert!(prompt.contains("other one says reject"));
        assert!(prompt.contains("other two says tolerate"));
        // Labels keep the seats' real identities (Seat B and Seat C here):
        // re-lettering would point each critique at the wrong seat.
        assert!(!prompt.contains("--- Seat A ---"));
        assert!(prompt.contains("--- Seat B ---"));
        assert!(prompt.contains("--- Seat C ---"));
        assert!(!prompt.contains("model-"));
    }

    #[test]
    fn round2_is_skipped_when_the_toggle_is_off() {
        let answers = vec![answer(0, "a"), answer(1, "b")];
        assert!(!should_run_round2(false, &answers));
        assert!(should_run_round2(true, &answers));
        assert!(!should_run_round2(true, &[answer(0, "only one")]));
        assert!(!should_run_round2(
            true,
            &[answer(0, "   "), answer(1, "one real")]
        ));
    }

    #[test]
    fn chair_prompt_carries_consensus_sections_and_answers() {
        let prompt = chair_prompt(
            "Question?",
            &[answer(0, "take zero"), answer(1, "take one")],
            &[answer(0, "critique zero")],
        );
        assert!(prompt.contains("Consensus"));
        assert!(prompt.contains("Unresolved trade-offs"));
        assert!(prompt.contains("Recommendation"));
        assert!(prompt.contains("take zero"));
        assert!(prompt.contains("critique zero"));
        let fallback = fallback_synthesis(&[answer(1, "second"), answer(0, "first")]);
        assert!(fallback.contains("## Seat A\n\nfirst"));
        assert!(fallback.contains("## Seat B\n\nsecond"));
    }

    #[test]
    fn terminal_state_requires_every_seat_terminal() {
        let mut seat = mesa_proto::TableSeatSummary {
            status: mesa_proto::TableSeatStatus::Running,
            ..mesa_proto::TableSeatSummary::default()
        };
        assert!(!all_seats_terminal(std::slice::from_ref(&seat)));
        seat.status = mesa_proto::TableSeatStatus::Completed;
        assert!(all_seats_terminal(std::slice::from_ref(&seat)));
        assert!(!all_seats_terminal(&[]));
    }
}
