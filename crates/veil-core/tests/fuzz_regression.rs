use std::path::Path;
use std::time::Instant;
use veil_config::{Config, MaskMode};
use veil_core::{
    apply_masks, apply_masks_spans, get_default_rules, scan_content, scan_data, MaskSpan,
    DEFAULT_PLACEHOLDER, RULE_ID_BINARY_FILE, RULE_ID_READ_ERROR,
};

const FUZZ_SEED: u64 = 0x5EED_F022_1919_0002;
const DEFAULT_ITERS: usize = 2_500;
const MAX_ITERS: usize = 50_000;

struct XorShift64Star {
    state: u64,
}

impl XorShift64Star {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 { 1 } else { seed },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn mutate_bytes(&mut self, base: &[u8], max_len: usize) -> Vec<u8> {
        let mut buf = base.to_vec();
        let ops = 1 + self.next_usize(4);
        for _ in 0..ops {
            match self.next_usize(5) {
                0 if !buf.is_empty() => {
                    let idx = self.next_usize(buf.len());
                    buf[idx] ^= 1u8 << self.next_usize(8);
                }
                1 if buf.len() < max_len => {
                    let idx = self.next_usize(buf.len() + 1);
                    let interesting = [
                        0x00, b'\n', b'\r', b'"', b'=', b':', b'{', b'}', b'[', b']', 0xef, 0xbb,
                        0xbf, 0xe2, 0x80, 0x8b, 0xae, 0xff,
                    ];
                    let b = if self.next_bool() {
                        interesting[self.next_usize(interesting.len())]
                    } else {
                        self.next_u64() as u8
                    };
                    buf.insert(idx, b);
                }
                2 if !buf.is_empty() => {
                    let idx = self.next_usize(buf.len());
                    buf.remove(idx);
                }
                3 if buf.len() + 16 < max_len => {
                    let tokens: &[&[u8]] = &[
                        b"\xE2\x80\x8B", // U+200B ZERO WIDTH SPACE
                        b"\xEF\xBB\xBF", // U+FEFF BOM / ZWNBSP
                        b"\xE2\x80\xAE", // U+202E RIGHT-TO-LEFT OVERRIDE
                        b"AKIA",
                        b"ghp_",
                        b"-----BEGIN",
                        b"====",
                        b"\0",
                    ];
                    let tok = tokens[self.next_usize(tokens.len())];
                    buf.extend_from_slice(tok);
                }
                _ if buf.len() > 2 => {
                    let start = self.next_usize(buf.len());
                    let end = start + self.next_usize(buf.len() - start);
                    buf.drain(start..end);
                }
                _ => {}
            }
        }
        buf
    }

    fn mutate_string(&mut self, base: &str, max_bytes: usize) -> String {
        let mut s = base.to_string();
        let fragments = [
            "\u{200B}",
            "\u{FEFF}",
            "\u{202E}",
            "\u{2066}",
            "\u{2069}",
            "\0",
            "\r\n",
            "=",
            ":",
            "\"",
            "\\",
            "{",
            "}",
            "[",
            "]",
            "AKIA",
            "ghp_",
            "secret_key=",
            "token:",
            "AAAA",
            "----",
        ];
        let ops = 1 + self.next_usize(4);
        for _ in 0..ops {
            if s.len() >= max_bytes {
                break;
            }
            let frag = fragments[self.next_usize(fragments.len())];
            match self.next_usize(3) {
                0 => s.push_str(frag),
                1 => {
                    let mut prefix = String::with_capacity(s.len() + frag.len());
                    prefix.push_str(frag);
                    prefix.push_str(&s);
                    s = prefix;
                }
                _ => {
                    let count = 1 + self.next_usize(12);
                    for _ in 0..count {
                        if s.len() + frag.len() > max_bytes {
                            break;
                        }
                        s.push_str(frag);
                    }
                }
            }
        }
        s
    }
}

fn fuzz_iters() -> usize {
    std::env::var("VEIL_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|n| n.clamp(1, MAX_ITERS))
        .unwrap_or(DEFAULT_ITERS)
}

#[test]
fn curated_synthetic_secrets_detected_and_benign_clean() {
    let rules = get_default_rules();
    let config = Config::default();
    let path = Path::new("config.env");

    // Synthetic non-example AWS Access Key ID & GitHub classic PAT
    let aws_sample = "AWS_ACCESS_KEY_ID=AKIA3X7K9M2P4Q8R6T5V\n";
    let aws_findings = scan_content(aws_sample, path, &rules, &config);
    assert!(
        !aws_findings.is_empty(),
        "synthetic AWS access key must be detected"
    );

    let gh_sample = "GITHUB_TOKEN=ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8\n";
    let gh_findings = scan_content(gh_sample, path, &rules, &config);
    assert!(
        !gh_findings.is_empty(),
        "synthetic GitHub token must be detected"
    );

    // BiDi / zero-width obfuscated secrets must also be detected and masked safely
    let bidi_aws = "AWS_ACCESS_KEY_ID=AK\u{200B}IA\u{202E}IOSF\u{200B}ODNN7EXAMPLE\n";
    let bidi_aws_findings = scan_content(bidi_aws, path, &rules, &config);
    assert!(
        bidi_aws_findings
            .iter()
            .any(|f| f.rule_id == "creds.aws.access_key_id"),
        "BiDi/zero-width obfuscated AWS key must be detected"
    );

    let bidi_gh = "GITHUB_TOKEN=ghp_\u{200B}1234567890abcdef\u{202E}1234567890abcdef1234\n";
    let bidi_gh_findings = scan_content(bidi_gh, path, &rules, &config);
    assert!(
        !bidi_gh_findings.is_empty(),
        "BiDi/zero-width obfuscated GitHub token must be detected"
    );

    // Benign strings must produce 0 findings
    let benign_samples = [
        "hello world\n",
        "service_name = \"payments-api\"\nport = 8080\n",
        "{\"status\":\"ok\",\"count\":42,\"items\":[\"alpha\",\"beta\"]}\n",
        "SELECT id, created_at FROM accounts WHERE active = true;\n",
        "normal japanese text: 日本語の通常テキスト\n",
    ];
    for sample in benign_samples {
        let findings = scan_content(sample, path, &rules, &config);
        assert!(
            findings.is_empty(),
            "benign input unexpectedly triggered findings: {sample:?} -> {findings:?}"
        );
    }

    // Binary NUL and invalid UTF-8 inputs handled deterministically without panic
    let bin_findings = scan_data(
        Path::new("blob.bin"),
        b"\x00\x01\x02AKIA3X7K9M2P4Q8R6T5V",
        &rules,
        &config,
    );
    assert_eq!(bin_findings.len(), 1);
    assert_eq!(bin_findings[0].rule_id, RULE_ID_BINARY_FILE);

    let utf8_findings = scan_data(
        Path::new("bad.txt"),
        &[0xff, 0xfe, b'a', b'b'],
        &rules,
        &config,
    );
    assert_eq!(utf8_findings.len(), 1);
    assert_eq!(utf8_findings[0].rule_id, RULE_ID_READ_ERROR);
}

#[test]
fn curated_unicode_obfuscation_nesting_and_redos_resilience() {
    let rules = get_default_rules();
    let config = Config::default();
    let path = Path::new("adversarial.txt");

    let deeply_nested_json = format!("{}\"k\":\"v\"{}", "{\"a\":".repeat(128), "}".repeat(128));
    let deeply_nested_yaml = (0..128)
        .map(|i| format!("{}k{i}:\n", "  ".repeat(i % 32)))
        .collect::<String>();
    let deeply_nested_toml = (0..64)
        .map(|i| format!("[a{i}.b{i}.c{i}]\nkey = \"{}\"\n", "x".repeat(64)))
        .collect::<String>();
    let repeated_tokens = format!(
        "{}\n{}\n{}\n",
        "AKIA".repeat(512),
        "ghp_".repeat(512),
        "-----BEGIN PRIVATE KEY-----".repeat(128)
    );
    let unicode_controls = format!(
        "\u{FEFF}token=\u{200B}abc\u{202E}def\u{2066}ghi\u{2069}\n\0after_nul\n{}",
        "\u{200B}\u{202E}".repeat(256)
    );

    let start = Instant::now();
    for sample in [
        &deeply_nested_json,
        &deeply_nested_yaml,
        &deeply_nested_toml,
        &repeated_tokens,
        &unicode_controls,
    ] {
        let _ = scan_content(sample, path, &rules, &config);
    }
    assert!(
        start.elapsed().as_secs_f64() < 5.0,
        "pathological adversarial corpus exceeded 5s budget: {:?}",
        start.elapsed()
    );
}

#[test]
fn deterministic_fuzz_regression_zero_panics_and_bounded_runtime() {
    let iters = fuzz_iters();
    let rules = get_default_rules();
    let config = Config::default();
    let mut rng = XorShift64Star::new(FUZZ_SEED);
    let path = Path::new("fuzz_input.txt");

    let byte_seeds: &[&[u8]] = &[
        b"AWS_ACCESS_KEY_ID=AKIA3X7K9M2P4Q8R6T5V",
        b"token=ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8",
        b"\x00\x01\x02\x03",
        b"\xff\xfe\xfd\xfc",
        b"{\"a\":{\"b\":{\"c\":\"value\"}}}",
        b"\xEF\xBB\xBF\xE2\x80\x8Bsecret=\xE2\x80\xAEvalue",
    ];
    let str_seeds: &[&str] = &[
        "key=value\n",
        "{\"nested\":{\"arr\":[1,2,3]}}",
        "[[table]]\nname = \"item\"\n",
        "a:\n  b:\n    c: true\n",
        "\u{200B}\u{FEFF}\u{202E}AKIA1234",
        "-----BEGIN RSA PRIVATE KEY-----\nMIIE",
    ];

    let start = Instant::now();
    for i in 0..iters {
        // 1. Binary / raw UTF-8 scan_data path
        let raw_base = byte_seeds[rng.next_usize(byte_seeds.len())];
        let raw_mut = rng.mutate_bytes(raw_base, 512);
        let _ = scan_data(path, &raw_mut, &rules, &config);

        // 2. UTF-8 scan_content + masking path
        let str_base = str_seeds[rng.next_usize(str_seeds.len())];
        let text = rng.mutate_string(str_base, 512);
        let findings = scan_content(&text, path, &rules, &config);

        // Exercise apply_masks and apply_masks_spans on valid UTF-8 char boundaries
        if !text.is_empty() {
            let mut char_bounds: Vec<usize> = text.char_indices().map(|(idx, _)| idx).collect();
            char_bounds.push(text.len());
            if char_bounds.len() >= 2 {
                let a = rng.next_usize(char_bounds.len() - 1);
                let b = a + 1 + rng.next_usize(char_bounds.len() - 1 - a);
                let start_pos = char_bounds[a];
                let end_pos = char_bounds[b];
                let mode = match i % 3 {
                    0 => MaskMode::Redact,
                    1 => MaskMode::Partial,
                    _ => MaskMode::Plain,
                };
                let mask_ranges: Vec<std::ops::Range<usize>> =
                    std::iter::once(start_pos..end_pos).collect();
                let _ = apply_masks(&text, mask_ranges, mode, DEFAULT_PLACEHOLDER);
                let _ = apply_masks_spans(
                    &text,
                    vec![MaskSpan {
                        start: start_pos,
                        end: end_pos,
                        placeholder: DEFAULT_PLACEHOLDER.to_string(),
                        priority: 10,
                    }],
                    mode,
                );
            }
        }
        let _ = findings.len();
    }

    if iters <= DEFAULT_ITERS {
        assert!(
            start.elapsed().as_secs_f64() < 5.0,
            "fuzz suite ({iters} iters) exceeded 5s budget: {:?}",
            start.elapsed()
        );
    }
}
