//! The way to the helper that runs the networks (`native/shape`). Android starts it in a process
//! of its own, and it calls back on a socket. It ends as soon as nobody holds a [`Worker`].

use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

use super::pack;
use crate::config::HOST_EVENT_SHAPE_WORKER;
use crate::transport::Transport;

const STARTS: Duration = Duration::from_secs(20);
/// The longest time without a word. Loading the big network takes longest.
const SILENCE: Duration = Duration::from_secs(4 * 60);
/// No answer is longer. The mask of a picture is 1 MB.
const LONGEST: usize = 16 << 20;
const DIED: &str = "The AI chip gave up. It needs about 7 GB of free memory: close other apps, \
                    also games and on-device models, and try again.";

pub struct Worker {
    stream: UnixStream,
    // Lets the helper go when this is dropped.
    _helper: Helper,
}

struct Helper(Arc<dyn Transport>);

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.host_event(HOST_EVENT_SHAPE_WORKER, 0);
    }
}

impl Worker {
    pub async fn start(data: &Path, transport: Arc<dyn Transport>) -> Result<Self, String> {
        let problem = |err: std::io::Error| format!("The 3D maker cannot start: {err}");
        let folder = data.join("shape");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)
            .map_err(problem)?;
        let socket = folder.join("socket");
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).map_err(problem)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).map_err(problem)?;
        let request = format!("{}\n{}\n", socket.display(), pack::folder(data).display());
        fs::write(folder.join("request"), request).map_err(problem)?;

        let helper = Helper(Arc::clone(&transport));
        transport
            .host_event(HOST_EVENT_SHAPE_WORKER, 1)
            .map_err(|err| format!("The 3D maker cannot start: {err}"))?;
        let caller = timeout(STARTS, listener.accept()).await;
        let _ = fs::remove_file(&socket);
        let (stream, _) = caller
            .map_err(|_| "The 3D maker did not start".to_owned())?
            .map_err(problem)?;
        // SAFETY: `getuid` takes nothing and cannot fail.
        let own = unsafe { libc::getuid() };
        if stream.peer_cred().map_err(problem)?.uid() != own {
            return Err("Another app wanted to be the 3D maker".to_owned());
        }
        let mut worker = Self {
            stream,
            _helper: helper,
        };
        worker.answer(&mut |_| {}).await?;
        Ok(worker)
    }

    /// Where the thing is in this small picture: high numbers are the thing.
    pub async fn mask(&mut self, picture: &[f32]) -> Result<Vec<f32>, String> {
        self.send(b'M', &[], picture).await?;
        self.answer(&mut |_| {}).await
    }

    /// Find the shape of the thing in the picture. After that its field can be asked.
    pub async fn draw(
        &mut self,
        picture: &[f32],
        steps: u32,
        guidance: f32,
        seed: u32,
        mut step: impl FnMut(u8) + Send,
    ) -> Result<(), String> {
        let mut wish = steps.to_le_bytes().to_vec();
        wish.extend(guidance.to_le_bytes());
        wish.extend(seed.to_le_bytes());
        self.send(b'D', &wish, picture).await?;
        self.answer(&mut step).await.map(drop)
    }

    /// The field at these places, which have three numbers each.
    pub async fn ask(&mut self, places: &[f32]) -> Result<Vec<f32>, String> {
        self.send(b'Q', &[], places).await?;
        let values = self.answer(&mut |_| {}).await?;
        match values.len() * 3 == places.len() {
            true => Ok(values),
            false => Err("The 3D maker answered too little".to_owned()),
        }
    }

    async fn send(&mut self, kind: u8, wish: &[u8], numbers: &[f32]) -> Result<(), String> {
        let size = (wish.len() + numbers.len() * 4) as u32;
        let mut frame = vec![kind];
        frame.extend(size.to_le_bytes());
        frame.extend(wish);
        frame.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
        let sent = self.stream.write_all(&frame).await;
        sent.map_err(|_| DIED.to_owned())
    }

    async fn answer(&mut self, step: &mut (dyn FnMut(u8) + Send)) -> Result<Vec<f32>, String> {
        loop {
            let frame = timeout(SILENCE, read_frame(&mut self.stream)).await;
            let frame = frame.map_err(|_| "The AI chip does not answer".to_owned())?;
            match frame.map_err(|_| DIED.to_owned())? {
                (b'p', body) => step(body.first().copied().unwrap_or(0)),
                (b'o', body) => {
                    let numbers = body.chunks_exact(4);
                    let numbers = numbers.map(|one| [one[0], one[1], one[2], one[3]]);
                    return Ok(numbers.map(f32::from_le_bytes).collect());
                }
                (_, why) => return Err(String::from_utf8_lossy(&why).into_owned()),
            }
        }
    }
}

async fn read_frame(from: &mut UnixStream) -> std::io::Result<(u8, Vec<u8>)> {
    let kind = from.read_u8().await?;
    let size = from.read_u32_le().await? as usize;
    if size > LONGEST {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; size];
    from.read_exact(&mut body).await?;
    Ok((kind, body))
}
