//! The real listening loop with the real speech engine, on recorded scenes. Lab only.
use super::*;
use crate::transport::RecordingTransport;
use std::process::Stdio;
use tokio::net::UnixStream;

fn root() -> PathBuf {
    std::env::var("VOICE_LAB").expect("VOICE_LAB").into()
}

async fn engine() -> Engine {
    let mut child = tokio::process::Command::new(root().join("transcribe"))
        .args([root().join("speech").as_os_str(), "cpu".as_ref()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("the engine");
    let mut input = child.stdin.take().expect("in");
    let mut output = child.stdout.take().expect("out");
    let n = output.read_u32_le().await.expect("ready");
    output.read_exact(&mut vec![0; n as usize]).await.expect("ready");
    let (data, peer) = UnixStream::pair().expect("pair");
    let (err, _) = UnixStream::pair().expect("pair");
    let (mut from, mut to) = peer.into_split();
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut from, &mut input).await;
    });
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut output, &mut to).await;
        drop(child);
    });
    Engine::from_pair(data, err, Arc::new(RecordingTransport::new()))
}

fn sound(name: &str) -> Vec<u8> {
    std::fs::read(root().join("scenes").join(name)).expect("a sound")[44..].to_vec()
}

/// Play it as a microphone would, and note what Mesa says and when.
async fn play(engine: &mut Engine, ears: Ears, pcm: &[u8]) -> Vec<(u64, Event)> {
    let frames = FrameQueue::new();
    frames.mark_ready();
    let (output, mut events) = mpsc::channel(4096);
    let cancel = CancellationToken::new();
    let tx = Reporter { run_id: 1, output, cancel: cancel.clone(), ears };
    let start = tokio::time::Instant::now();
    let feed = async {
        for (at, pcm) in pcm.chunks_exact(640).enumerate() {
            tokio::time::sleep_until(start + Duration::from_millis(20 * at as u64)).await;
            frames.push(Frame { pcm: pcm.to_vec(), protected: false });
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    };
    let mut heard = Vec::new();
    let collect = async {
        while let Some(Event::Scoped { event, .. }) = events.recv().await {
            heard.push((start.elapsed().as_millis() as u64, *event));
        }
    };
    let ended = tokio::select! {
        ended = live(engine, &frames, &tx, &cancel) => ended.err(),
        () = feed => None,
        () = collect => None,
    };
    if let Some(reason) = ended {
        println!("RESULT stopped: {reason}");
    }
    heard
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scenes() {
    let list = std::fs::read_to_string(root().join("scenes/list.txt")).expect("a list");
    let at_once = Arc::new(tokio::sync::Semaphore::new(3));
    let mut owners: Vec<(String, speaker::Voice)> = Vec::new();
    for name in list.lines().filter_map(|l| l.strip_prefix("owner ")) {
        let dir = tempfile::tempdir().expect("a folder");
        std::fs::create_dir_all(packs::speaker_directory(dir.path())).expect("a folder");
        let ears = Ears::default();
        ears.set(speaker::Listen::Lesson);
        let mut lessons = speaker::Lessons::default();
        let mut engine = engine().await;
        for (_, event) in play(&mut engine, ears, &sound(&format!("{name}.wav"))).await {
            if let Event::Lesson { text, sample, .. } = event {
                lessons.hear(dir.path(), &text, sample);
            }
        }
        match speaker::Voice::load(dir.path()) {
            Some(voice) => owners.push((name.to_owned(), voice)),
            None => println!("RESULT not taught: {name}: {}", lessons.note),
        }
    }
    let owners = Arc::new(owners);
    let mut all = Vec::new();
    for line in list.lines().filter(|l| l.starts_with("scene ")) {
        let (line, owners, at_once) = (line.to_owned(), owners.clone(), at_once.clone());
        all.push(tokio::spawn(async move {
            let _turn = at_once.acquire().await;
            let mut words = line.split('\t');
            let name = words.next().unwrap_or_default().trim_start_matches("scene ").to_owned();
            let owner = words.next().unwrap_or_default().to_owned();
            let Some((_, voice)) = owners.iter().find(|(o, _)| *o == owner) else { return };
            let ears = Ears::default();
            ears.set(speaker::Listen::Only(voice.clone()));
            let mut engine = engine().await;
            let mut said = String::new();
            for (at, event) in play(&mut engine, ears, &sound(&name)).await {
                if let Event::SpeechText { text, done, .. } = event {
                    if done || !text.is_empty() {
                        said += &format!("{}{at}:{text}|", if done { "=" } else { "~" });
                    }
                }
            }
            println!("HEARD {line}\t{said}");
        }));
    }
    for one in all {
        one.await.expect("a scene");
    }
}
