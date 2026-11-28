const DOC55: &str = include_str!("../../../docs/archive/55-aerlyn-wire-vs-upstream-direct-connect.md");

#[test]
fn good_tier_meets_docs55_lan_criterion() {
    use opsdesk_net::tcp_conn::{TcpTier, TCP_MAX_VIDEO_FPS, TCP_MAX_VIDEO_KBPS};

    assert_eq!(TCP_MAX_VIDEO_FPS, 30);
    assert_eq!(TCP_MAX_VIDEO_KBPS, 8_000);
    assert_eq!(TcpTier::Good.limits(), (30, 8_000, 256 * 1024));
    assert!(DOC55.contains("Good 30fps/8Mbps/256KiB"));
}
