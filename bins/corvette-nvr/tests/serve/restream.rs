use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::cell::Cell;
use std::net::{Ipv4Addr, SocketAddr};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, UdpSocket},
};

pub(super) const PASSWORD: &str = "restream-test-secret";
pub(super) struct Viewer {
    pub(super) socket: BufReader<TcpStream>,
    seq: u32,
    session: String,
    auth: String,
}
impl Viewer {
    pub(super) async fn connect(addr: SocketAddr) -> Self {
        Self {
            socket: BufReader::new(TcpStream::connect(addr).await.expect("RTSP connection")),
            seq: 0,
            session: String::new(),
            auth: String::new(),
        }
    }
    async fn request(&mut self, method: &str, path: &str, extra: &str, expected: u16) -> String {
        self.seq += 1;
        let addr = self.socket.get_ref().peer_addr().expect("peer");
        let req = format!(
            "{method} rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: {}\r\n{}{}{}\r\n",
            self.seq, self.auth, self.session, extra
        );
        self.socket
            .write_all(req.as_bytes())
            .await
            .expect("request");
        let mut reply = String::new();
        while !reply.ends_with("\r\n\r\n") {
            assert_ne!(
                self.socket.read_line(&mut reply).await.expect("response"),
                0
            );
        }
        assert!(
            reply.starts_with(&format!("RTSP/1.0 {expected} ")),
            "{reply}"
        );
        assert!(reply.contains(&format!("CSeq: {}\r\n", self.seq)));
        if let Some(len) = reply
            .lines()
            .find_map(|s| s.strip_prefix("Content-Length: "))
        {
            let mut body = vec![0; len.parse().expect("length")];
            self.socket.read_exact(&mut body).await.expect("SDP");
            reply.push_str(&String::from_utf8(body).expect("UTF8"));
        }
        assert!(!reply.contains(PASSWORD));
        reply
    }
    pub(super) async fn play(&mut self, camera: &str, format: &str, transport: &str) -> String {
        let options = self.request("OPTIONS", camera, "", 200).await;
        assert!(options.contains("DESCRIBE, SETUP, PLAY, GET_PARAMETER, TEARDOWN"));
        let challenge = self.request("DESCRIBE", camera, "", 401).await;
        assert!(challenge.contains("WWW-Authenticate: Basic realm="));
        self.request(
            "DESCRIBE",
            camera,
            "Authorization: Basic ZG9vcjp3cm9uZw==\r\n",
            401,
        )
        .await;
        self.auth = format!(
            "Authorization: Basic {}\r\n",
            STANDARD.encode(format!("{camera}:{PASSWORD}"))
        );
        self.request("DESCRIBE", "other", "", 401).await;
        let desc = self.request("DESCRIBE", camera, "", 200).await;
        assert!(
            desc.contains("Content-Type: application/sdp") && desc.contains(format),
            "{desc}"
        );
        assert!(desc.contains("a=control:track1\r\n"));
        self.request(
            "SETUP",
            &format!("{camera}/track1"),
            "Transport: RTP/AVP;multicast\r\n",
            461,
        )
        .await;
        self.request("PLAY", camera, "", 454).await;
        let setup = self
            .request(
                "SETUP",
                &format!("{camera}/track1"),
                &format!("Transport: {transport}\r\n"),
                200,
            )
            .await;
        assert!(setup.contains(transport), "{setup}");
        self.request("PLAY", camera, "Session: bogus\r\n", 454)
            .await;
        let token = setup
            .lines()
            .find_map(|s| s.strip_prefix("Session: "))
            .expect("session");
        self.session = format!("Session: {token}\r\n");
        self.request(
            "SETUP",
            &format!("{camera}/track1"),
            &format!("Transport: {transport}\r\n"),
            455,
        )
        .await;
        self.request("PLAY", camera, "", 200).await;
        setup
    }
    pub(super) async fn frame(&mut self) -> Vec<u8> {
        assert_eq!(
            self.socket
                .read_u16()
                .await
                .expect("RTSP interleaved channel after PLAY"),
            0x2402
        );
        let mut payload = vec![0; self.socket.read_u16().await.expect("length") as usize];
        self.socket.read_exact(&mut payload).await.expect("RTP");
        payload
    }
}

pub(super) async fn local_addr() -> SocketAddr {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("port")
        .local_addr()
        .expect("addr")
}

pub(super) async fn exercise_viewers(addr: SocketAddr) {
    let connect = async || {
        let mut viewer = Viewer::connect(addr).await;
        viewer
            .play("cam1", "H264/90000", "RTP/AVP/TCP;unicast;interleaved=2-3")
            .await;
        viewer.frame().await;
        viewer
    };
    // Stop draining one TCP stream while a sibling consumes complete frames.
    // Reconnect both to check the recording path across client churn.
    sleep(Duration::from_secs(3)).await;
    for _ in 0..2 {
        let (_stalled, mut active) = tokio::join!(connect(), connect());
        let mut frames = 0;
        while frames < 180 {
            let packet = active.frame().await;
            if packet[1] & 0x80 != 0 {
                frames += 1;
            }
        }
    }
}

async fn run(
    format: String,
    units: &'static [(u32, &str, bool)],
    record: bool,
    phase: &Cell<&'static str>,
) {
    phase.set("camera setup");
    let root = tempfile::tempdir().expect("root");
    let cfg = root.path().join("config.yml");
    let camera = listener().await;
    let upstream = camera.local_addr().expect("addr");
    let addr = local_addr().await;
    let role = if record { "record" } else { "live" };
    fs::write(
        &cfg,
        format!(
            r#"restream:
  port: {}
  streams: {{door: {PASSWORD}, other: separate-password}}
cameras:
  other: {{enabled: false}}
  door:
    record: {{enabled: {record}, continuous_days: 1}}
    streams: [{{url: 'rtsp://{upstream}/video/', roles: [{role}]}}]
"#,
            addr.port()
        ),
    )
    .expect("config");
    let server = Server::start(&cfg);
    let mut input = rtsp::open(&camera, &format).await.into_inner();
    let mut tcp = Viewer::connect(addr).await;
    let mut udp = Viewer::connect(addr).await;
    let (recv, port) = loop {
        let recv = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("UDP");
        let port = recv.local_addr().expect("port").port();
        if port != u16::MAX {
            break (recv, port);
        }
    };
    let offer = format!("RTP/AVP;unicast;client_port={port}-{}", u32::from(port) + 1);
    let mut frame = 0;
    let mut send = async |index: usize| {
        let unit = (frame, units[index].1, true);
        rtsp::send_units(&mut input, &[unit], frame as u16 + 1).await;
        frame += 1;
    };
    send(0).await;
    phase.set("TCP and UDP PLAY");
    let setup = tokio::select! {
        ready = async {
            tokio::join!(tcp.play("door", &format, "RTP/AVP/TCP;unicast;interleaved=2-3"), udp.play("door", &format, &offer))
        } => ready.1,
        _ = async { loop { sleep(Duration::from_millis(30)).await; send(1).await; } } => unreachable!(),
    };
    // Delta frames before the next IDR must not reach either new client.
    send(1).await;
    send(0).await;
    send(1).await;
    let mut last = None;
    let phases = [
        ("TCP first IDR", "UDP first IDR"),
        ("TCP delta", "UDP delta"),
    ];
    for (index, (tcp_phase, udp_phase)) in phases.into_iter().enumerate() {
        phase.set(tcp_phase);
        let data = tcp.frame().await;
        let mut buf = [0; 1500];
        phase.set(udp_phase);
        let (n, peer) = recv.recv_from(&mut buf).await.expect("udp packet");
        assert!(setup.contains(&format!("server_port={}-", peer.port())));
        let picture = STANDARD.decode(units[index].1).expect("picture");
        for rtp in [&data[..], &buf[..n]] {
            assert_eq!(&rtp[..2], &[128, 224]);
            assert_eq!(&rtp[12..], picture);
        }
        let seq = u16::from_be_bytes(data[2..4].try_into().expect("seq"));
        let pts = u32::from_be_bytes(data[4..8].try_into().expect("timestamp"));
        if let Some((s, t)) = last {
            assert_eq!(seq.wrapping_sub(s), 1);
            assert_eq!(pts.wrapping_sub(t), 45_000);
        }
        last = Some((seq, pts));
    }
    phase.set("UDP keepalive and teardown");
    udp.request("GET_PARAMETER", "door", "", 200).await;
    udp.request("TEARDOWN", "door", "", 200).await;
    assert!(udp.socket.read_u8().await.is_err());
    assert!(
        timeout(Duration::from_millis(40), camera.accept())
            .await
            .is_err()
    );
    // A new upstream epoch needs new SDP. Do not leave a client on a dead queue.
    phase.set("upstream disconnect and flush");
    drop(input);
    assert!(tcp.socket.read_u8().await.is_err());
    assert!(!server.stop(Signal::TERM, true).await.contains(PASSWORD));
    let media = root.path().join("recordings");
    if record {
        recorded(&media, "door", 1).await;
    } else {
        assert!(!media.exists());
    }
}

// @REQ-STR-005
#[tokio::test]
async fn authenticated_clients_share_one_camera_over_tcp_and_udp() {
    let codec = Cell::new("H264");
    let phase = Cell::new("start");
    timeout(Duration::from_secs(8), async {
        run(rtsp::h264(), rtsp::AVC, true, &phase).await;
        codec.set("H265");
        run(rtsp::H265.to_owned(), rtsp::HEVC, false, &phase).await;
    })
    .await
    .unwrap_or_else(|_| panic!("restream deadline: {} {}", codec.get(), phase.get()));
}

// @REQ-STR-005
#[tokio::test]
async fn occupied_port_and_missing_role_fail_before_a_camera_connection() {
    let root = tempfile::tempdir().expect("root");
    let path = root.path().join("config.yml");
    let busy = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    for (role, expected) in [
        ("detect", "restream requires"),
        ("live", "Cannot start loopback RTSP"),
    ] {
        let port = busy.local_addr().expect("port").port();
        fs::write(
            &path,
            format!(
                r#"restream: {{port: {port}, streams: {{door: {PASSWORD}}}}}
cameras:
  door:
    record: {{enabled: false, continuous_days: 0}}
    streams: [{{url: 'rtsp://192.0.2.1/', roles: [{role}]}}]
"#
            ),
        )
        .expect("config");
        let mut server = Server::start(&path);
        timeout(Duration::from_secs(3), async {
            while server
                .0
                .as_mut()
                .expect("child")
                .try_wait()
                .expect("exit")
                .is_none()
            {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("must reject invalid startup");
        let output = server
            .0
            .take()
            .expect("child")
            .wait_with_output()
            .expect("output");
        if let Some(handle) = server.2.take() {
            handle.join().expect("stderr reader");
        }
        let stderr = server.1.lock().expect("stderr buffer").clone();
        let log = String::from_utf8_lossy(&stderr);
        assert!(!output.status.success());
        assert!(log.contains(expected), "{log}");
        assert!(!log.contains(PASSWORD));
    }
}
