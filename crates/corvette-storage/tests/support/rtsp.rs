//! Shared synthetic camera for storage and binary-level tests.
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub fn h264() -> String {
    format!("H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets={SPS},{PPS}")
}

// Two frames of synthetic black video, libx264 constrained baseline at 2 fps.
// SPS, PPS and slices are carried individually per RFC 6184, without Annex B prefixes.
const SPS: &str = "Z0LACtkJbARAAAADAEAAAAMBA8SJkg==";
const PPS: &str = "aMuDyyA=";
const IDR: &str = "ZYiEBTyYoAA/vyddeA==";
const P: &str = "QZo4CXlg";
const START: u32 = u32::MAX - 20_000;

pub async fn reply(io: &mut BufReader<TcpStream>, method: &str, headers: &str, body: &str) {
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(io.read_line(&mut request).await.expect("request"), 0);
    }
    assert!(request.starts_with(method));
    assert!(!request.contains('@'));
    let seq = request
        .lines()
        .find_map(|l| l.strip_prefix("CSeq: "))
        .expect("CSeq");
    let response = format!(
        "RTSP/1.0 200 OK\r\nCSeq: {seq}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    io.write_all(response.as_bytes()).await.expect("reply");
}

// Change resolution from 32x32 to 64x32 at the fourth GOP.
pub const AVC: &[(u32, &str, bool)] = &[
    (0, IDR, true),
    (1, P, true),
    (2, IDR, true),
    (3, P, true),
    (4, IDR, true),
    (5, P, true),
    (6, "Z0LACtkEWwEQAAADABAAAAMAQPEiZIA=", false),
    (6, PPS, false),
    (6, "ZYiEBTyYoAA/vycnJ11114A=", true),
    (7, "QZo4CXiY", true),
];

pub async fn open(listener: &TcpListener, format: &str) -> BufReader<TcpStream> {
    open_tracks(listener, format, false).await
}

pub async fn open_tracks(
    listener: &TcpListener,
    format: &str,
    audio: bool,
) -> BufReader<TcpStream> {
    let (socket, peer) = tokio::time::timeout(std::time::Duration::from_secs(4), listener.accept())
        .await
        .expect("camera connection deadline")
        .expect("accept camera connection");
    assert_eq!(peer.ip(), listener.local_addr().expect("address").ip());
    negotiate(socket, format, audio).await
}

pub async fn negotiate(socket: TcpStream, format: &str, audio: bool) -> BufReader<TcpStream> {
    let mut io = BufReader::new(socket);
    let mut sdp = format!(
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=test\r\nt=0 0\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 {format}\r\na=control:track1\r\n"
    );
    if audio {
        sdp.push_str("m=audio 0 RTP/AVP 97\r\na=rtpmap:97 MPEG4-GENERIC/48000/1\r\na=fmtp:97 streamtype=5;profile-level-id=1;mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config=1188\r\na=control:track2\r\n");
    }
    reply(
        &mut io,
        "DESCRIBE",
        "Content-Type: application/sdp\r\n",
        &sdp,
    )
    .await;
    reply(
        &mut io,
        "SETUP",
        "Session: test\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n",
        "",
    )
    .await;
    if audio {
        reply(
            &mut io,
            "SETUP",
            "Session: test\r\nTransport: RTP/AVP/TCP;unicast;interleaved=2-3\r\n",
            "",
        )
        .await;
    }
    let mut headers = "Session: test\r\n".to_owned();
    if audio {
        headers.push_str(&format!(
            "RTP-Info: url=track1;seq=1;rtptime={START},url=track2;seq=1;rtptime={START}\r\n"
        ));
    }
    reply(&mut io, "PLAY", &headers, "").await;

    io
}

pub fn append_rtp(bytes: &mut Vec<u8>, seq: u16, ticks: u32, marker: bool, nal: &[u8]) {
    bytes.extend_from_slice(&[b'$', 0]);
    bytes.extend_from_slice(
        &u16::try_from(12 + nal.len())
            .expect("RTP length")
            .to_be_bytes(),
    );
    bytes.extend_from_slice(&[0x80, if marker { 0xe0 } else { 0x60 }]);
    bytes.extend_from_slice(&seq.to_be_bytes());
    bytes.extend_from_slice(&START.wrapping_add(ticks).to_be_bytes());
    bytes.extend_from_slice(&42_u32.to_be_bytes());
    bytes.extend_from_slice(nal);
}

pub async fn camera(
    listener: &TcpListener,
    format: String,
    units: &[(u32, &str, bool)],
) -> TcpStream {
    let mut socket = open(listener, &format).await.into_inner();
    send_units(&mut socket, units, 1).await;
    socket
}

pub async fn send_units(socket: &mut TcpStream, units: &[(u32, &str, bool)], first: u16) {
    send_units_at_rate(socket, units, first, 45_000).await;
}

pub async fn send_units_at_rate(
    socket: &mut TcpStream,
    units: &[(u32, &str, bool)],
    first: u16,
    ticks_per_frame: u32,
) {
    for (seq, (frame, encoded, marker)) in units.iter().copied().enumerate() {
        let nal = STANDARD.decode(encoded).expect("fixture NAL");
        let mut bytes = Vec::new();
        append_rtp(
            &mut bytes,
            first + seq as u16,
            frame * ticks_per_frame,
            marker,
            &nal,
        );
        socket.write_all(&bytes).await.expect("interleaved RTP");
    }
}

// Synthetic black frames, libx265 at 2 fps, no B-frames.
pub const HEVC: &[(u32, &str, bool)] = &[
    (0, "KAGvePhedf/+UYD7NWZ2vA==", true),
    (1, "AgHQCX4QxvD0UnE=", true),
];

pub const H265: &str = "H265/90000\r\na=fmtp:96 sprop-vps=QAEMAf//AWAAAAMAkAAAAwAAAwAekoCQ;sprop-sps=QgEBAWAAAAMAkAAAAwAAAwAeoCCDFlkq5MrwFoCAAAADAIAAAAMBBA==;sprop-pps=RAHBc9CJ";

// Public Hopper portrait on a black frame; see the Coral fixture README.
pub const PORTRAIT: &str = "H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets=Z0LAFtkAoDOhAAADAAEAAAMABA8WLkg=,aMuAjLI=";
pub const PHOTO: &str = include_str!("hopper.idr.b64");
