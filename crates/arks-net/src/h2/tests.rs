use super::client::split_h2_authority_and_path;
use super::hpack::HUFFMAN_TABLE;
use super::*;
use crate::HttpsPolicy;
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

#[test]
fn rfc7541_huffman_table_satisfies_kraft_and_appendix_c_vectors() {
    // Exact Kraft sum for 257-symbol complete canonical Huffman tree = 2^30.
    let kraft: u64 = HUFFMAN_TABLE
        .iter()
        .map(|&(_, len)| 1u64 << (30 - len))
        .sum();
    assert_eq!(kraft, 1u64 << 30, "Huffman Kraft sum must equal 2^30");

    // RFC 7541 Appendix C.4 & C.6 official Huffman wire test vectors.
    let vectors: &[(&str, &[u8])] = &[
        (
            "www.example.com",
            &[
                0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff,
            ],
        ),
        ("no-cache", &[0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf]),
        (
            "custom-key",
            &[0x25, 0xa8, 0x49, 0xe9, 0x5b, 0xa9, 0x7d, 0x7f],
        ),
        (
            "custom-value",
            &[0x25, 0xa8, 0x49, 0xe9, 0x5b, 0xb8, 0xe8, 0xb4, 0xbf],
        ),
        ("302", &[0x64, 0x02]),
        ("private", &[0xae, 0xc3, 0x77, 0x1a, 0x4b]),
        (
            "Mon, 21 Oct 2013 20:13:21 GMT",
            &[
                0xd0, 0x7a, 0xbe, 0x94, 0x10, 0x54, 0xd4, 0x44, 0xa8, 0x20, 0x05, 0x95, 0x04, 0x0b,
                0x81, 0x66, 0xe0, 0x82, 0xa6, 0x2d, 0x1b, 0xff,
            ],
        ),
        (
            "https://www.example.com",
            &[
                0x9d, 0x29, 0xad, 0x17, 0x18, 0x63, 0xc7, 0x8f, 0x0b, 0x97, 0xc8, 0xe9, 0xae, 0x82,
                0xae, 0x43, 0xd3,
            ],
        ),
        ("gzip", &[0x9b, 0xd9, 0xab]),
        (
            "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
            &[
                0x94, 0xe7, 0x82, 0x1d, 0xd7, 0xf2, 0xe6, 0xc7, 0xb3, 0x35, 0xdf, 0xdf, 0xcd, 0x5b,
                0x39, 0x60, 0xd5, 0xaf, 0x27, 0x08, 0x7f, 0x36, 0x72, 0xc1, 0xab, 0x27, 0x0f, 0xb5,
                0x29, 0x1f, 0x95, 0x87, 0x31, 0x60, 0x65, 0xc0, 0x03, 0xed, 0x4e, 0xe5, 0xb1, 0x06,
                0x3d, 0x50, 0x07,
            ],
        ),
    ];
    for &(plain, wire) in vectors {
        assert_eq!(huffman_encode(plain.as_bytes()), wire, "encode `{plain}`");
        assert_eq!(
            huffman_decode(wire).unwrap(),
            plain.as_bytes(),
            "decode `{plain}`"
        );
    }

    // Round-trip every byte value 0..=255.
    let all_bytes: Vec<u8> = (0u8..=255u8).collect();
    let encoded = huffman_encode(&all_bytes);
    assert_eq!(huffman_decode(&encoded).unwrap(), all_bytes);

    // Reject invalid non-1s padding and EOS symbol.
    assert!(huffman_decode(&[0x3f, 0xff, 0xff, 0xff]).is_err());
    assert!(huffman_decode(&[0xff]).is_err());
}

#[test]
fn hpack_static_dynamic_and_huffman_roundtrip() {
    // RFC 7541 Appendix C.4.1 -> C.4.2 -> C.4.3 stateful dynamic-table + Huffman decode.
    let mut dec = HpackDecoder::new(4096);
    let req1 = [
        0x82, 0x86, 0x84, 0x41, 0x8c, 0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90,
        0xf4, 0xff,
    ];
    let h1 = dec.decode_block(&req1).unwrap();
    assert_eq!(
        h1,
        vec![
            (":method".into(), "GET".into()),
            (":scheme".into(), "http".into()),
            (":path".into(), "/".into()),
            (":authority".into(), "www.example.com".into()),
        ]
    );
    // Second request references dynamic index 62 (`:authority: www.example.com`).
    let req2 = [
        0x82, 0x86, 0x84, 0xbe, 0x58, 0x86, 0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf,
    ];
    let h2 = dec.decode_block(&req2).unwrap();
    assert_eq!(
        h2,
        vec![
            (":method".into(), "GET".into()),
            (":scheme".into(), "http".into()),
            (":path".into(), "/".into()),
            (":authority".into(), "www.example.com".into()),
            ("cache-control".into(), "no-cache".into()),
        ]
    );

    // Encoder round-trip with static + custom + sensitive headers.
    let enc = HpackEncoder::new();
    let headers = vec![
        (":method".into(), "POST".into()),
        (":path".into(), "/repo.git/git-upload-pack".into()),
        (":scheme".into(), "https".into()),
        (":authority".into(), "[::1]:8443".into()),
        ("git-protocol".into(), "version=2".into()),
        ("authorization".into(), "Bearer secret".into()),
    ];
    let encoded = enc.encode_block(&headers);
    let mut dec2 = HpackDecoder::new(4096);
    assert_eq!(dec2.decode_block(&encoded).unwrap(), headers);
}

#[test]
fn frame_codec_roundtrip_and_size_limit() {
    let mut wire = Vec::new();
    write_frame(&mut wire, FRAME_DATA, FLAG_END_STREAM, 3, b"hello h2").unwrap();
    let mut cursor = std::io::Cursor::new(&wire);
    let frame = read_frame(&mut cursor, DEFAULT_MAX_FRAME_SIZE)
        .unwrap()
        .unwrap();
    assert_eq!(frame.frame_type, FRAME_DATA);
    assert_eq!(frame.flags, FLAG_END_STREAM);
    assert_eq!(frame.stream_id, 3);
    assert_eq!(frame.payload, b"hello h2");
    assert!(
        read_frame(&mut cursor, DEFAULT_MAX_FRAME_SIZE)
            .unwrap()
            .is_none()
    );

    // Reject frame larger than max_frame_size.
    let mut cursor2 = std::io::Cursor::new(&wire);
    assert!(read_frame(&mut cursor2, 4).is_err());
}

#[test]
fn loopback_h2_roundtrip_with_large_body_ping_and_goaway() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let srv = thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        serve_h2_connection(sock, 2 * 1024 * 1024, |req| {
            assert_eq!(req.method, "POST");
            assert_eq!(req.path, "/echo?k=1");
            assert!(
                req.headers
                    .iter()
                    .any(|(k, v)| k == "git-protocol" && v == "version=2")
            );
            // Echo back a body > 128 KiB to exercise bidirectional WINDOW_UPDATE.
            let mut body = req.body;
            body.extend_from_slice(b"-echoed");
            H2Response {
                status: 200,
                headers: vec![
                    ("content-type".into(), "application/octet-stream".into()),
                    ("x-h2-server".into(), "arks".into()),
                ],
                body,
            }
        })
        .unwrap();
    });

    let payload: Vec<u8> = (0..(180 * 1024)).map(|i| (i % 251) as u8).collect();
    let mut expected = payload.clone();
    expected.extend_from_slice(b"-echoed");

    let url = format!("http://{addr}/echo?k=1");
    let resp = h2_request_over_tcp_or_tls(
        &url,
        &HttpsPolicy::default(),
        "POST",
        &[("Git-Protocol".into(), "version=2".into())],
        &payload,
    )
    .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("x-h2-server"), Some("arks"));
    assert_eq!(resp.body, expected);
    srv.join().unwrap();
}

#[test]
fn loopback_h2_ping_ack_and_goaway_handling() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let srv = thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        serve_h2_connection(sock, 1024 * 1024, |_req| H2Response {
            status: 200,
            headers: vec![("content-type".into(), "text/plain".into())],
            body: b"pong".to_vec(),
        })
        .unwrap();
    });

    let mut client = TcpStream::connect(addr).unwrap();
    client.write_all(H2_PREFACE).unwrap();
    write_settings(&mut client, &[(SETTINGS_ENABLE_PUSH, 0)]).unwrap();
    let ping_opaque = *b"12345678";
    write_frame(&mut client, FRAME_PING, 0, 0, &ping_opaque).unwrap();
    client.flush().unwrap();

    let mut saw_ping_ack = false;
    for _ in 0..8 {
        let frame = read_frame(&mut client, DEFAULT_MAX_FRAME_SIZE)
            .unwrap()
            .unwrap();
        if frame.frame_type == FRAME_PING && (frame.flags & FLAG_ACK != 0) {
            assert_eq!(frame.payload, ping_opaque);
            saw_ping_ack = true;
            break;
        }
    }
    assert!(
        saw_ping_ack,
        "server must echo PING ACK with identical 8-byte payload"
    );
    write_goaway(&mut client, 0, ERR_NO_ERROR).unwrap();
    client.flush().unwrap();
    srv.join().unwrap();
}

#[test]
fn pipelined_second_stream_arriving_mid_flow_control_is_not_dropped() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let srv = thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        serve_h2_connection(sock, 1024 * 1024, |req| match req.path.as_str() {
            "/stream1" => H2Response {
                status: 200,
                headers: vec![("content-type".into(), "application/octet-stream".into())],
                body: vec![b'A'; 512],
            },
            "/stream3" => H2Response {
                status: 200,
                headers: vec![("content-type".into(), "text/plain".into())],
                body: b"second-stream-ok".to_vec(),
            },
            _ => H2Response {
                status: 404,
                headers: Vec::new(),
                body: Vec::new(),
            },
        })
        .unwrap();
    });

    let mut client = TcpStream::connect(addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    client.write_all(H2_PREFACE).unwrap();
    // Tiny initial stream window (64 bytes) so stream 1 stalls in send_server_response.
    write_settings(
        &mut client,
        &[
            (SETTINGS_ENABLE_PUSH, 0),
            (SETTINGS_INITIAL_WINDOW_SIZE, 64),
        ],
    )
    .unwrap();
    let enc = HpackEncoder::new();
    let b1 = enc.encode_block(&[
        (":method".into(), "GET".into()),
        (":path".into(), "/stream1".into()),
        (":scheme".into(), "http".into()),
        (":authority".into(), addr.to_string()),
    ]);
    write_header_block(&mut client, 1, &b1, true, DEFAULT_MAX_FRAME_SIZE).unwrap();
    client.flush().unwrap();

    // Read until we receive the first 64-byte DATA chunk of stream 1 (server is now blocked waiting on WINDOW_UPDATE).
    let mut s1_body = Vec::new();
    let mut s3_body = Vec::new();
    let mut s1_done = false;
    let mut s3_done = false;
    let mut sent_s3 = false;
    while !(s1_done && s3_done) {
        let frame = read_frame(&mut client, DEFAULT_MAX_FRAME_SIZE)
            .unwrap()
            .unwrap();
        match frame.frame_type {
            FRAME_DATA if frame.stream_id == 1 => {
                s1_body.extend_from_slice(&frame.payload);
                if frame.flags & FLAG_END_STREAM != 0 {
                    s1_done = true;
                } else if !sent_s3 {
                    // Pipeline stream 3 while server is waiting for stream 1 WINDOW_UPDATE!
                    let b3 = enc.encode_block(&[
                        (":method".into(), "GET".into()),
                        (":path".into(), "/stream3".into()),
                        (":scheme".into(), "http".into()),
                        (":authority".into(), addr.to_string()),
                    ]);
                    write_header_block(&mut client, 3, &b3, true, DEFAULT_MAX_FRAME_SIZE).unwrap();
                    // Now release stream 1 flow-control window.
                    write_window_update(&mut client, 1, 1024).unwrap();
                    client.flush().unwrap();
                    sent_s3 = true;
                }
            }
            FRAME_DATA if frame.stream_id == 3 => {
                s3_body.extend_from_slice(&frame.payload);
                if frame.flags & FLAG_END_STREAM != 0 {
                    s3_done = true;
                }
            }
            _ => {}
        }
    }
    assert!(
        sent_s3,
        "stream 3 must have been pipelined mid-flow-control"
    );
    assert_eq!(s1_body, vec![b'A'; 512]);
    assert_eq!(s3_body, b"second-stream-ok");
    write_goaway(&mut client, 0, ERR_NO_ERROR).unwrap();
    client.flush().unwrap();
    srv.join().unwrap();
}

#[test]
fn client_waits_for_continuation_after_headers_end_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let srv = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut preface = [0u8; 24];
        read_exact_retry(&mut sock, &mut preface).unwrap();
        assert_eq!(&preface, H2_PREFACE);
        write_settings(&mut sock, &[]).unwrap();
        sock.flush().unwrap();

        // Drain until client stream 1 HEADERS arrives.
        loop {
            let frame = read_frame(&mut sock, DEFAULT_MAX_FRAME_SIZE)
                .unwrap()
                .unwrap();
            if frame.frame_type == FRAME_HEADERS && frame.stream_id == 1 {
                break;
            }
        }
        let enc = HpackEncoder::new();
        let full_block = enc.encode_block(&[
            (":status".into(), "204".into()),
            ("x-split-header".into(), "joined-via-continuation".into()),
        ]);
        let mid = full_block.len() / 2;
        // Send HEADERS with END_STREAM set but END_HEADERS cleared, followed by CONTINUATION(END_HEADERS).
        write_frame(
            &mut sock,
            FRAME_HEADERS,
            FLAG_END_STREAM,
            1,
            &full_block[..mid],
        )
        .unwrap();
        write_frame(
            &mut sock,
            FRAME_CONTINUATION,
            FLAG_END_HEADERS,
            1,
            &full_block[mid..],
        )
        .unwrap();
        sock.flush().unwrap();
        // Wait for client GOAWAY.
        let _ = read_frame(&mut sock, DEFAULT_MAX_FRAME_SIZE);
    });

    let url = format!("http://{addr}/split-headers");
    let resp = h2_request_over_tcp_or_tls(&url, &HttpsPolicy::default(), "GET", &[], &[])
        .expect("client must wait for CONTINUATION after HEADERS(END_STREAM)");
    assert_eq!(resp.status, 204);
    assert_eq!(
        resp.header("x-split-header"),
        Some("joined-via-continuation")
    );
    assert!(resp.body.is_empty());
    srv.join().unwrap();
}

#[test]
fn window_update_overflow_zero_increment_and_max_concurrent_streams() {
    // 1. Server rejects connection WINDOW_UPDATE overflow > 2^31 - 1 with GOAWAY(FLOW_CONTROL_ERROR).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        serve_h2_connection(sock, 1024, |_req| H2Response {
            status: 200,
            headers: Vec::new(),
            body: Vec::new(),
        })
    });
    let mut client = TcpStream::connect(addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    client.write_all(H2_PREFACE).unwrap();
    write_settings(&mut client, &[]).unwrap();
    write_window_update(&mut client, 0, MAX_FLOW_CONTROL_WINDOW as u32).unwrap();
    client.flush().unwrap();
    let mut saw_flow_err = false;
    for _ in 0..8 {
        let Some(frame) = read_frame(&mut client, DEFAULT_MAX_FRAME_SIZE).unwrap() else {
            break;
        };
        if frame.frame_type == FRAME_GOAWAY && frame.payload.len() >= 8 {
            let code = u32::from_be_bytes([
                frame.payload[4],
                frame.payload[5],
                frame.payload[6],
                frame.payload[7],
            ]);
            assert_eq!(code, ERR_FLOW_CONTROL_ERROR);
            saw_flow_err = true;
            break;
        }
    }
    assert!(saw_flow_err, "server must send GOAWAY(FLOW_CONTROL_ERROR)");
    assert!(srv.join().unwrap().is_err());

    // 2. Client rejects server WINDOW_UPDATE with inc == 0 and overflow > 2^31 - 1.
    for (bad_inc, expect_substr) in [
        (0u32, "zero WINDOW_UPDATE"),
        (MAX_FLOW_CONTROL_WINDOW as u32, "exceeded 2^31-1"),
    ] {
        let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let a2 = l2.local_addr().unwrap();
        let s2 = thread::spawn(move || {
            let (mut sock, _) = l2.accept().unwrap();
            let mut p = [0u8; 24];
            read_exact_retry(&mut sock, &mut p).unwrap();
            write_settings(&mut sock, &[]).unwrap();
            write_frame(&mut sock, FRAME_WINDOW_UPDATE, 0, 0, &bad_inc.to_be_bytes()).unwrap();
            sock.flush().unwrap();
            while let Ok(Some(f)) = read_frame(&mut sock, DEFAULT_MAX_FRAME_SIZE) {
                if f.frame_type == FRAME_GOAWAY {
                    break;
                }
            }
        });
        let res = h2_request_over_tcp_or_tls(
            &format!("http://{a2}/"),
            &HttpsPolicy::default(),
            "GET",
            &[],
            &[],
        );
        let err = res.expect_err("client must reject invalid WINDOW_UPDATE");
        assert!(
            err.contains(expect_substr),
            "unexpected error `{err}` (expected `{expect_substr}`)"
        );
        s2.join().unwrap();
    }

    // 3. Server enforces SETTINGS_MAX_CONCURRENT_STREAMS = 128 with RST_STREAM(REFUSED_STREAM).
    let l3 = TcpListener::bind("127.0.0.1:0").unwrap();
    let a3 = l3.local_addr().unwrap();
    let s3 = thread::spawn(move || {
        let (sock, _) = l3.accept().unwrap();
        serve_h2_connection(sock, 1024, |_req| H2Response {
            status: 204,
            headers: vec![("content-length".into(), "0".into())],
            body: Vec::new(),
        })
        .unwrap();
    });
    let mut c3 = TcpStream::connect(a3).unwrap();
    c3.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    c3.write_all(H2_PREFACE).unwrap();
    write_settings(&mut c3, &[]).unwrap();
    let enc = HpackEncoder::new();
    let hdr_block = enc.encode_block(&[
        (":method".into(), "POST".into()),
        (":path".into(), "/open".into()),
        (":scheme".into(), "http".into()),
        (":authority".into(), a3.to_string()),
    ]);
    // Open 128 concurrent unfinished streams (no END_STREAM).
    for i in 0..MAX_CONCURRENT_STREAMS {
        let sid = (i as u32) * 2 + 1;
        write_header_block(&mut c3, sid, &hdr_block, false, DEFAULT_MAX_FRAME_SIZE).unwrap();
    }
    // 129th stream must be refused with RST_STREAM(REFUSED_STREAM).
    let refused_sid = (MAX_CONCURRENT_STREAMS as u32) * 2 + 1;
    write_header_block(
        &mut c3,
        refused_sid,
        &hdr_block,
        true,
        DEFAULT_MAX_FRAME_SIZE,
    )
    .unwrap();
    c3.flush().unwrap();
    let mut saw_refused = false;
    for _ in 0..16 {
        let frame = read_frame(&mut c3, DEFAULT_MAX_FRAME_SIZE)
            .unwrap()
            .unwrap();
        if frame.frame_type == FRAME_RST_STREAM && frame.stream_id == refused_sid {
            let code = u32::from_be_bytes([
                frame.payload[0],
                frame.payload[1],
                frame.payload[2],
                frame.payload[3],
            ]);
            assert_eq!(code, ERR_REFUSED_STREAM);
            saw_refused = true;
            break;
        }
    }
    assert!(
        saw_refused,
        "129th concurrent stream must get RST_STREAM(REFUSED_STREAM)"
    );
    write_goaway(&mut c3, 0, ERR_NO_ERROR).unwrap();
    c3.flush().unwrap();
    s3.join().unwrap();
}

#[test]
fn url_query_fragment_proxy_fallback_and_204_omits_content_length() {
    assert_eq!(
        split_h2_authority_and_path("host?q=1#frag"),
        ("host", "/?q=1".into())
    );
    assert_eq!(
        split_h2_authority_and_path("[::1]:8443?a=1#top"),
        ("[::1]:8443", "/?a=1".into())
    );
    assert_eq!(
        split_h2_authority_and_path("host/p/q?x=2#sec"),
        ("host", "/p/q?x=2".into())
    );
    assert_eq!(
        split_h2_authority_and_path("host#onlyfrag"),
        ("host", "/".into())
    );

    let proxied = HttpsPolicy {
        proxy: Some("http://127.0.0.1:8888".into()),
        ..Default::default()
    };
    let err = h2_request_over_tcp_or_tls("https://example.com?q=1#frag", &proxied, "GET", &[], &[])
        .expect_err("proxied request must signal HTTP/1.1 fallback");
    assert!(is_h2_fallback_error(&err), "unexpected error: {err}");

    // 204 No Content MUST omit content-length (RFC 9110 §8.6).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = thread::spawn(move || {
        let (sock, _) = listener.accept().unwrap();
        serve_h2_connection(sock, 1024, |req| {
            assert_eq!(req.path, "/?q=1");
            H2Response {
                status: 204,
                headers: vec![
                    ("content-length".into(), "0".into()),
                    ("x-check".into(), "no-cl".into()),
                ],
                body: Vec::new(),
            }
        })
        .unwrap();
    });
    let resp = h2_request_over_tcp_or_tls(
        &format!("http://{addr}?q=1#frag"),
        &HttpsPolicy::default(),
        "GET",
        &[],
        &[],
    )
    .unwrap();
    assert_eq!(resp.status, 204);
    assert_eq!(resp.header("x-check"), Some("no-cl"));
    assert!(
        resp.header("content-length").is_none(),
        "204 response must not include content-length header"
    );
    srv.join().unwrap();
}
