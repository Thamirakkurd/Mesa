//! Measuring how fast a model runs on this phone.
//!
//! How fast each processor is depends on the phone, its drivers and the model, and
//! some drivers give wrong answers. So nothing is assumed: the same two questions are
//! asked in every way the model can run, and only a way that answers sensibly counts.

use std::time::{Duration, Instant};

use mesa_proto::{LocalProcessor, LocalSpeed};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::worker::Worker;
use super::{EnsureRequest, LocalLlmService};

/// Longest wait for one answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);
/// The same for the short check before a chip is used for the first time.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// A question whose answer is easy to check.
const COUNT: &str = "Write the numbers from one to twelve as English words, separated by commas.";

/// Every way to run `request`: each processor, with and without its booster.
fn ways(request: &EnsureRequest) -> Vec<(LocalProcessor, bool)> {
    [
        LocalProcessor::Npu,
        LocalProcessor::Gpu,
        LocalProcessor::Cpu,
    ]
    .into_iter()
    .flat_map(|processor| [(processor, false), (processor, true)])
    .filter(|(_, boosted)| !boosted || request.draft.is_some())
    .collect()
}

/// Measure every way in turn. `before` hears what is next, `after` what it measured.
pub async fn measure(
    service: &LocalLlmService,
    request: &EnsureRequest,
    cancel: &CancellationToken,
    mut before: impl FnMut(usize, usize, LocalProcessor, bool),
    mut after: impl FnMut(LocalSpeed),
) {
    // Nobody else may use the engine, or both would be measured.
    let mut lease = tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        lease = service.worker.clone().lock_owned() => lease,
    };
    if let Some(mut worker) = lease.take() {
        let _ = worker.process.kill().await;
    }
    service.offline("");
    let ways = ways(request);
    let mut broken = Vec::new();
    for (index, (processor, boosted)) in ways.iter().copied().enumerate() {
        // A processor that failed on its own fails with a booster too.
        if broken.contains(&processor) {
            continue;
        }
        before(index + 1, ways.len(), processor, boosted);
        let speed = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            speed = one_way(request, processor, boosted) => speed,
        };
        if !speed.works() && !boosted {
            broken.push(processor);
        }
        after(speed);
    }
}

async fn one_way(request: &EnsureRequest, processor: LocalProcessor, boosted: bool) -> LocalSpeed {
    let mut speed = LocalSpeed {
        model: request.model_file.clone(),
        processor,
        boosted,
        ..LocalSpeed::default()
    };
    if let Err(err) = try_one_way(request, &mut speed).await {
        log::info!("speed test, {} boosted={boosted}: {err}", processor.label());
        speed.error = err.chars().take(120).collect();
    }
    speed
}

async fn try_one_way(request: &EnsureRequest, speed: &mut LocalSpeed) -> Result<(), String> {
    let started = Instant::now();
    let mut worker = Worker::start(request, speed.processor, speed.boosted).await?;
    speed.load = started.elapsed().as_secs().max(1) as u32;
    // A long list to read, and an answer that is easy to check.
    let list: String = (1..=60)
        .map(|n| format!("{n} Button \"Item number {n}\"\n"))
        .collect();
    let (answer, reading) = ask(&mut worker, &format!("{list}\n{COUNT}"), 48).await?;
    judge(&answer)?;
    // Ordinary text shows what a booster really brings.
    let question = "Explain in four short sentences why the sea is salty.";
    let (_, writing) = ask(&mut worker, question, 96).await?;
    speed.read = rate(&reading, "prompt_n", "prompt_ms")?;
    speed.write = rate(&writing, "predicted_n", "predicted_ms")?;
    let _ = worker.process.kill().await;
    Ok(())
}

/// Whether the engine calculates correctly where it runs now. Some drivers do not.
pub(super) async fn check(worker: &mut Worker) -> Result<(), String> {
    let asked = tokio::time::timeout(CHECK_TIMEOUT, ask(worker, COUNT, 32));
    let (answer, _) = asked.await.map_err(|_| "Too slow".to_owned())??;
    judge(&answer)
}

fn judge(answer: &str) -> Result<(), String> {
    let answer = answer.to_lowercase();
    let known = ["five", "six", "seven"];
    if known.iter().all(|word| answer.contains(word)) {
        Ok(())
    } else {
        Err("Gave a wrong answer".to_owned())
    }
}

/// Ask one question and return the answer with the engine's own timing.
async fn ask(worker: &mut Worker, question: &str, limit: u32) -> Result<(String, Value), String> {
    let body = json!({
        "model": "test",
        "stream": true,
        "temperature": 0,
        "max_tokens": limit,
        "cache_prompt": false,
        "chat_template_kwargs": {"enable_thinking": false},
        "messages": [{"role": "user", "content": question}],
    });
    worker.send(body.to_string().as_bytes()).await?;
    let read = async {
        let mut events = Vec::new();
        loop {
            let frame = worker.receive().await.ok_or("The engine stopped")?;
            if frame.is_empty() {
                return Ok::<_, String>(events);
            }
            if frame.starts_with(b"error ") {
                return Err(String::from_utf8_lossy(&frame[6..]).into_owned());
            }
            events.extend(frame);
        }
    };
    let events = tokio::time::timeout(ANSWER_TIMEOUT, read)
        .await
        .map_err(|_| "Too slow".to_owned())??;
    Ok(read_answer(&String::from_utf8_lossy(&events)))
}

/// Put the answer together from the engine's event stream.
fn read_answer(events: &str) -> (String, Value) {
    let (mut answer, mut timings) = (String::new(), Value::Null);
    for event in events
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
    {
        if let Some(text) = event["choices"][0]["delta"]["content"].as_str() {
            answer.push_str(text);
        }
        if event["timings"].is_object() {
            timings = event["timings"].clone();
        }
    }
    (answer, timings)
}

fn rate(timings: &Value, count: &str, time: &str) -> Result<u32, String> {
    match (timings[count].as_f64(), timings[time].as_f64()) {
        (Some(count), Some(ms)) if count > 0.0 && ms > 0.0 => {
            Ok((count * 1000.0 / ms).round().max(1.0) as u32)
        }
        _ => Err("The engine gave no timing".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_llm::worker::{tests::request, Draft};

    #[test]
    fn every_processor_is_tried_and_boosters_only_when_installed() {
        let mut request = request();
        assert_eq!(ways(&request).len(), 3);
        request.draft = Some(Draft {
            path: "/data/booster.gguf".into(),
            booster: true,
        });
        let ways = ways(&request);
        assert_eq!(ways.len(), 6);
        assert_eq!(ways[1], (LocalProcessor::Npu, true));
    }

    #[test]
    fn answers_and_timing_are_read_from_the_stream() {
        let events = "data: {\"choices\":[{\"delta\":{\"content\":\"one, \"}}]}\n\n\
            data: {\"choices\":[{\"delta\":{\"content\":\"two\"}}],\
            \"timings\":{\"prompt_n\":500,\"prompt_ms\":250.0,\
            \"predicted_n\":30,\"predicted_ms\":1000.0}}\n\ndata: [DONE]\n\n";
        let (answer, timings) = read_answer(events);
        assert_eq!(answer, "one, two");
        assert_eq!(rate(&timings, "prompt_n", "prompt_ms"), Ok(2000));
        assert_eq!(rate(&timings, "predicted_n", "predicted_ms"), Ok(30));
        assert!(rate(&Value::Null, "prompt_n", "prompt_ms").is_err());
    }

    #[tokio::test]
    async fn a_stopped_test_measures_nothing() {
        let service = LocalLlmService::new();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut measured = 0;
        let before = |_, _, _, _| {};
        measure(&service, &request(), &cancel, before, |_| measured += 1).await;
        assert_eq!(measured, 0);
    }

    #[tokio::test]
    async fn a_missing_engine_is_reported_once_per_processor() {
        let mut request = request();
        request.draft = Some(Draft {
            path: "/data/booster.gguf".into(),
            booster: true,
        });
        let mut speeds = Vec::new();
        measure(
            &LocalLlmService::new(),
            &request,
            &CancellationToken::new(),
            |_, _, _, _| {},
            |speed| speeds.push(speed),
        )
        .await;
        assert_eq!(speeds.len(), 3);
        assert!(speeds.iter().all(|speed| !speed.works()));
    }
}
