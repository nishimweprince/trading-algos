//! Golden signing vectors (tests/vectors/sign_*.txt). The signatures were made
//! independently with OpenSSL from a fixed test seed, so these check our
//! signing strings and Ed25519 use against another implementation.

use pk_bpx::bpx::sign::{BpxSigner, CancelId, Param, Params, cancel_params, s};

struct Vector {
    name: String,
    seed: [u8; 32],
    vk: String,
    message: String,
    signature: String,
}

fn load() -> Vec<Vector> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors");
    let mut out = Vec::new();
    let mut paths: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    paths.sort();
    for p in paths {
        let text = std::fs::read_to_string(&p).unwrap();
        let field =
            |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}: "))).unwrap().trim().to_owned();
        let seed_hex = field("seed_hex");
        let seed: Vec<u8> =
            (0..32).map(|i| u8::from_str_radix(&seed_hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        out.push(Vector {
            name: p.file_stem().unwrap().to_string_lossy().into_owned(),
            seed: seed.try_into().unwrap(),
            vk: field("verifying_key_b64"),
            message: field("message"),
            signature: field("signature_b64"),
        });
    }
    out
}

fn order(client: u64, price: &str, side: &str) -> Params {
    vec![
        ("symbol", s("SOL_USDC")),
        ("side", s(side)),
        ("orderType", s("Limit")),
        ("price", s(price)),
        ("quantity", s("1.75")),
        ("clientId", Param::Int(client)),
        ("timeInForce", s("GTC")),
        ("postOnly", Param::Bool(true)),
        ("selfTradePrevention", s("RejectTaker")),
    ]
}

/// The message our code builds for each vector.
fn built(name: &str) -> String {
    const TS: i64 = 1_764_763_200_000;
    match name {
        "sign_single_order" => {
            BpxSigner::signing_string("orderExecute", &order(268_435_457, "142.31", "Bid"), TS, 1000)
        }
        "sign_batch_two" => BpxSigner::batch_signing_string(
            &[order(268_435_458, "142.31", "Bid"), order(268_435_459, "142.45", "Ask")],
            TS,
            1000,
        ),
        "sign_cancel" => BpxSigner::signing_string(
            "orderCancel",
            &cancel_params("SOL_USDC", &CancelId::Order("28".into())),
            TS,
            5000,
        ),
        "sign_cancel_all" => {
            BpxSigner::signing_string("orderCancelAll", &vec![("symbol", s("SOL_USDC"))], TS, 5000)
        }
        "sign_ws_subscribe" => format!("instruction=subscribe&timestamp={TS}&window=5000"),
        other => panic!("vector {other} has no builder"),
    }
}

#[test]
fn every_vector_matches_openssl() {
    let vs = load();
    assert_eq!(vs.len(), 5);
    for v in vs {
        let signer = BpxSigner::from_seed(v.seed);
        assert_eq!(signer.verifying_key_b64(), v.vk, "{}: verifying key", v.name);
        assert_eq!(built(&v.name), v.message, "{}: signing string", v.name);
        assert_eq!(signer.sign(&v.message), v.signature, "{}: signature", v.name);
    }
}

#[test]
fn ws_signature_matches_its_vector() {
    let v = load().into_iter().find(|v| v.name == "sign_ws_subscribe").unwrap();
    let [vk, sig, ts, w] = BpxSigner::from_seed(v.seed).ws_signature(1_764_763_200_000, 5000);
    assert_eq!((vk, sig, ts, w), (v.vk, v.signature, "1764763200000".to_owned(), "5000".to_owned()));
}
