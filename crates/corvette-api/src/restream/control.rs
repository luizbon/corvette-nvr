//! One RTSP presentation per connection. All media operations check the requested mount.
use super::{Mount, Mounts, digest, rtp::Sender, transport::Transport};
use base64::{Engine, engine::general_purpose::STANDARD};
use corvette_media::{PacketBus, PacketSubscription, VideoParametersCodec, VideoStream};
use rtsp_types::{Message, Method, ParseError, Version, headers};
use std::{
    io::{self, ErrorKind::InvalidData},
    net::IpAddr,
    sync::Arc,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::watch,
    time::timeout,
};

type Request = rtsp_types::Request<Vec<u8>>;
const DEADLINE: Duration = Duration::from_secs(5);
const MAX_REQUEST: usize = 16 * 1024;

struct Reader {
    socket: OwnedReadHalf,
    buffer: Vec<u8>,
}
impl Reader {
    // Cancellation safe: incomplete control messages survive a concurrent frame send.
    async fn request(&mut self) -> io::Result<Request> {
        loop {
            match Message::parse(&self.buffer) {
                Ok((msg, n)) => {
                    self.buffer.drain(..n);
                    match msg {
                        Message::Request(req) if req.version() == Version::V1_0 => return Ok(req),
                        Message::Data(_) => continue, // interleaved client RTCP
                        _ => return Err(InvalidData.into()),
                    }
                }
                Err(ParseError::Incomplete(_)) => {
                    let room = MAX_REQUEST.saturating_sub(self.buffer.len());
                    let n = (&mut self.socket)
                        .take(room as u64)
                        .read_buf(&mut self.buffer)
                        .await?;
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                }
                Err(_) => return Err(InvalidData.into()),
            }
        }
    }
}

fn header<'a>(req: &'a Request, key: &headers::HeaderName) -> &'a str {
    req.header(key).map_or("", |v| v.as_str())
}
fn authorize<'a>(req: &Request, mounts: &'a Mounts) -> Option<&'a Mount> {
    let path = req.request_uri()?.path().trim_matches('/');
    let id = if req.method() == Method::Setup {
        path.strip_suffix("/track1")?
    } else {
        path
    };
    let mount = mounts.0.get(id)?;
    let (scheme, token) = header(req, &headers::AUTHORIZATION).split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    bool::from(mount.credential.ct_eq(&digest(token))).then_some(mount)
}
fn sdp(video: &VideoStream) -> Option<String> {
    let media = match video.parameters.as_ref()? {
        VideoParametersCodec::H264 { sps, pps } => format!(
            "H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets={},{}",
            STANDARD.encode(sps),
            STANDARD.encode(pps)
        ),
        VideoParametersCodec::H265 { vps, sps, pps } => format!(
            "H265/90000\r\na=fmtp:96 sprop-vps={};sprop-sps={};sprop-pps={}",
            STANDARD.encode(vps),
            STANDARD.encode(sps),
            STANDARD.encode(pps)
        ),
        _ => return None,
    };
    Some(format!(
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=Corvette\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 {media}\r\na=control:track1\r\n"
    ))
}

#[derive(Clone)]
struct Source {
    lease: crate::Lease,
    epoch: watch::Receiver<Option<Arc<PacketBus>>>,
    video: Arc<VideoStream>,
}
impl Source {
    fn subscribe(epoch: &watch::Receiver<Option<Arc<PacketBus>>>) -> Option<PacketSubscription> {
        let current = epoch.borrow();
        if current.has_changed() {
            return None; // A new upstream needs its own DESCRIBE.
        }
        current.as_ref()?.subscribe_video(8).ok()
    }
    async fn describe(mount: &Mount) -> Option<Self> {
        let lease = mount.privacy.acquire()?;
        let mut epoch = mount.source.clone();
        epoch.mark_unchanged();
        let sub = Self::subscribe(&epoch)?;
        let pkt = tokio::select! {
            biased;
            () = lease.revoked.cancelled() => return None,
            pkt = timeout(DEADLINE, sub.recv()) => pkt.ok()??,
        };
        Some(Self {
            lease,
            epoch,
            video: pkt.video.clone()?,
        })
    }
}

#[derive(Default)]
struct Session {
    mounts: Arc<Mounts>,
    source: Option<Source>,
    sender: Option<Sender>,
    token: String,
    playback: Option<PacketSubscription>,
    closed: bool,
}
const UNAVAILABLE: &str = "503 Service Unavailable";
const STATE: &str = "455 Method Not Valid in This State";
const CHALLENGE: &str = "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"Corvette\"";
impl Session {
    async fn handle(
        &mut self,
        req: &Request,
        peer: IpAddr,
    ) -> Result<(String, String), &'static str> {
        if req.method() == Method::Options {
            return Ok((
                "Public: OPTIONS, DESCRIBE, SETUP, PLAY, GET_PARAMETER, TEARDOWN\r\n".into(),
                String::new(),
            ));
        }
        let mount = authorize(req, &self.mounts).ok_or(CHALLENGE)?;
        if req.method() == Method::Describe && self.sender.is_none() {
            let source = Source::describe(mount).await.ok_or(UNAVAILABLE)?;
            let body = sdp(&source.video).ok_or(UNAVAILABLE)?;
            self.source = Some(source);
            return Ok(("Content-Type: application/sdp\r\n".into(), body));
        }
        let source = self.source.as_ref().ok_or(STATE)?;
        if !source.epoch.same_channel(&mount.source) {
            return Err(STATE);
        }
        let mut headers = String::new();
        if req.method() == Method::Setup && self.sender.is_none() {
            let (transport, selected) = Transport::setup(header(req, &headers::TRANSPORT), peer)
                .await
                .map_err(|_| "461 Unsupported Transport")?;
            self.sender = Some(Sender::new(transport).map_err(|_| UNAVAILABLE)?);
            self.token = format!("{:016x}", getrandom::u64().map_err(|_| UNAVAILABLE)?);
            headers = format!("Transport: {selected}\r\n");
        } else {
            self.command(req)?;
        }
        Ok((
            format!("{headers}Session: {}\r\n", self.token),
            String::new(),
        ))
    }
    fn command(&mut self, req: &Request) -> Result<(), &'static str> {
        if self.sender.is_none() || header(req, &headers::SESSION) != self.token {
            return Err("454 Session Not Found");
        }
        match req.method() {
            Method::Play => {
                // Reserve the queue before 200 OK: the first IDR can arrive immediately.
                // A repeated PLAY must not discard packets already waiting for this client.
                if self.playback.is_none() {
                    let source = self.source.as_ref().ok_or(STATE)?;
                    self.playback = Some(Source::subscribe(&source.epoch).ok_or(UNAVAILABLE)?);
                }
            }
            Method::GetParameter => (),
            Method::Teardown => self.closed = true,
            _ => return Err(STATE),
        }
        Ok(())
    }
    async fn reply(
        &mut self,
        req: &Request,
        out: &mut OwnedWriteHalf,
        peer: IpAddr,
    ) -> io::Result<()> {
        let seq = header(req, &headers::CSEQ)
            .parse::<u32>()
            .map_err(|_| InvalidData)?;
        let (status, fields, body) = match self.handle(req, peer).await {
            Ok((fields, body)) => ("200 OK", fields, body),
            Err(status) => (status, String::new(), String::new()),
        };
        let data = format!(
            "RTSP/1.0 {status}\r\nCSeq: {seq}\r\n{fields}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        timeout(DEADLINE, out.write_all(data.as_bytes())).await?
    }
}

pub(super) async fn client(socket: TcpStream, peer: IpAddr, mounts: Arc<Mounts>) -> io::Result<()> {
    let (read, mut out) = socket.into_split();
    let mut reader = Reader {
        socket: read,
        buffer: Vec::with_capacity(MAX_REQUEST),
    };
    let mut session = Session {
        mounts,
        ..Session::default()
    };
    while !session.closed && session.playback.is_none() {
        let read = timeout(DEADLINE, reader.request());
        let req = if let Some(source) = &session.source {
            tokio::select! {
                biased;
                () = source.lease.revoked.cancelled() => return Ok(()),
                req = read => req??,
            }
        } else {
            read.await??
        };
        session.reply(&req, &mut out, peer).await?;
    }
    if session.closed {
        return Ok(());
    }
    let Source {
        mut epoch,
        video,
        lease,
    } = session.source.as_ref().ok_or(InvalidData)?.clone();
    let mut started = false;
    while !session.closed {
        let sub = session.playback.as_ref().ok_or(InvalidData)?;
        tokio::select! {
            biased;
            () = lease.revoked.cancelled() => break,
            _ = epoch.changed() => break,
            req = reader.request() => session.reply(&req?, &mut out, peer).await?,
            pkt = sub.recv() => {
                let pkt = pkt.ok_or(InvalidData)?;
                // Reconnect or a parameter change requires a new SDP, not a stale decoder.
                if !Arc::ptr_eq(pkt.video.as_ref().ok_or(InvalidData)?, &video) { break; }
                started |= pkt.is_keyframe;
                if started {
                    let sender = session.sender.as_mut().ok_or(InvalidData)?;
                    tokio::select! {
                        biased;
                        () = lease.revoked.cancelled() => break,
                        sent = timeout(DEADLINE, sender.send(&mut out, &pkt)) => sent??,
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::restream::Publisher;

    fn command(method: &str, token: &str) -> Request {
        let raw = format!(
            "{method} rtsp://localhost/door RTSP/1.0\r\nCSeq: 1\r\nSession: {token}\r\n\r\n"
        );
        let (Message::Request(req), _) = Message::parse(raw.as_bytes()).expect("parse") else {
            panic!("not a request")
        };
        req
    }

    fn prepared() -> (Session, Publisher, Arc<PacketBus>) {
        use corvette_media::{MediaCodec, StreamDescriptor};
        let root = tempfile::tempdir().expect("root");
        let id = corvette_domain::CameraId::new("door").expect("camera");
        let gate = crate::Privacy::load(root.path(), &id, true, false).expect("privacy");
        let bus = Arc::new(PacketBus::new(id));
        let (tx, epoch) = watch::channel(Some(bus.clone()));
        let source = Source {
            lease: gate.acquire().expect("admitted"),
            epoch,
            video: Arc::new(VideoStream {
                parameters: None,
                start_unix_us: 0,
                descriptor: StreamDescriptor {
                    codec: MediaCodec::H264,
                    dimensions: None,
                    clock_rate: 90_000,
                    extradata: Default::default(),
                },
            }),
        };
        let session = Session {
            source: Some(source),
            token: "valid".into(),
            sender: Some(Sender::new(Transport::Interleaved(2)).expect("sender")),
            ..Session::default()
        };
        (session, Publisher(tx), bus)
    }

    // @REQ-STR-005
    #[test]
    fn play_acceptance_already_captures_the_first_keyframe() {
        use corvette_media::{EncodedPacket, MediaCodec};
        let (mut session, _publisher, bus) = prepared();
        assert_eq!(
            session.command(&command("PLAY", "wrong")),
            Err("454 Session Not Found")
        );
        assert_eq!(session.command(&command("GET_PARAMETER", "valid")), Ok(()));
        assert_eq!(bus.subscriber_count(), 0);
        let play = command("PLAY", "valid");
        assert_eq!(session.command(&play), Ok(()));
        // The client can trigger the only IDR before the control task runs again.
        let idr = Arc::new(EncodedPacket {
            camera_id: bus.camera_id().clone(),
            role: corvette_domain::StreamRole::Live,
            codec: MediaCodec::H264,
            video: Some(session.source.as_ref().expect("source").video.clone()),
            pts_us: 0,
            dts_us: 0,
            is_keyframe: true,
            payload: vec![0, 0, 0, 1, 0x65].into(),
        });
        assert_eq!(bus.publish(idr.clone()).delivered, 1);
        assert_eq!(session.command(&play), Ok(()));
        assert_eq!(bus.subscriber_count(), 1);
        let queued = session
            .playback
            .as_ref()
            .expect("playing")
            .try_recv()
            .expect("IDR");
        assert!(Arc::ptr_eq(&queued, &idr));
        drop(session);
        assert_eq!(bus.subscriber_count(), 0);
    }

    // @REQ-STR-005
    #[test]
    fn play_cannot_attach_to_a_replacement_epoch_without_new_sdp() {
        let (mut session, publisher, bus) = prepared();
        let next = Arc::new(PacketBus::new(bus.camera_id().clone()));
        publisher.set_source(Some(next.clone()));
        assert_eq!(session.command(&command("PLAY", "valid")), Err(UNAVAILABLE));
        assert_eq!((bus.subscriber_count(), next.subscriber_count()), (0, 0));
    }

    // @REQ-STR-005
    #[tokio::test]
    async fn authorization_is_per_mount_even_with_two_valid_service_accounts() {
        use corvette_domain::CameraId;
        use corvette_security::SecretValue;
        let mut mounts = Mounts::default();
        let mut sources = Vec::new();
        for id in ["door", "yard"] {
            let name = CameraId::new(id).expect("camera");
            sources.push(mounts.register(
                &name,
                &SecretValue::new(format!("{id}-service-secret")).expect("password"),
                crate::Privacy::load(std::path::Path::new("."), &name, true, false).expect("gate"),
            ));
        }
        let mut session = Session {
            mounts: Arc::new(mounts),
            ..Session::default()
        };
        let peer = std::net::Ipv4Addr::LOCALHOST.into();
        for (camera, user, expected) in [
            ("door", "door", UNAVAILABLE),
            ("yard", "yard", UNAVAILABLE),
            ("yard", "door", CHALLENGE),
            ("door", "yard", CHALLENGE),
        ] {
            let token = STANDARD.encode(format!("{user}:{user}-service-secret"));
            let raw = format!(
                "DESCRIBE rtsp://localhost/{camera} RTSP/1.0\r\nCSeq: 1\r\nAuthorization: Basic {token}\r\n\r\n"
            );
            let (Message::Request(req), _) = Message::parse(raw.as_bytes()).expect("parse") else {
                panic!("not a request")
            };
            assert_eq!(
                session
                    .handle(&req, peer)
                    .await
                    .expect_err("offline or denied"),
                expected
            );
        }
    }

    // @REQ-STR-005
    #[tokio::test]
    async fn control_limits_and_interleaved_receiver_reports() {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let mut peer = TcpStream::connect(socket.local_addr().expect("addr"))
            .await
            .expect("peer");
        let (socket, _) = socket.accept().await.expect("accept").0.into_split();
        let mut reader = Reader {
            socket,
            buffer: Vec::new(),
        };
        let report = b"$\x01\x00\x04abcd";
        peer.write_all(report).await.expect("RTCP");
        let options = format!(
            "OPTIONS * RTSP/1.0\r\nCSeq: 22\r\nUser-Agent: {}\r\n\r\n",
            "A".repeat(4096)
        );
        peer.write_all(options.as_bytes()).await.expect("send");
        let req = reader.request().await.expect("OPTIONS");
        assert_eq!(header(&req, &headers::CSEQ), "22");
        peer.write_all(b"OPTIONS * RTSP/2.0\r\nCSeq: 23\r\n\r\n")
            .await
            .expect("version");
        assert!(reader.request().await.is_err());
        peer.write_all(&vec![b'A'; 16384])
            .await
            .expect("huge header");
        assert!(
            timeout(Duration::from_secs(1), reader.request())
                .await
                .expect("bounded")
                .is_err()
        );
    }
}
