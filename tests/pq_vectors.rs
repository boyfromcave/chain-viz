// Copyright (c) 2026 The Ycash developers
// Distributed under the MIT software license, see the accompanying
// file LICENSE or https://www.opensource.org/licenses/mit-license.php .

//! The node lines' shared post-quantum address vectors (decision D-9): `tests/fixtures/pq_address_vectors.json` is
//! a byte-identical copy of ycash-dd / ycash6 `src/test/data/pq_address_vectors.json` (`up/b2-pq-prefix`); its
//! sha256 is pinned here so a drift fails. Every valid vector decodes to its own chain, coin, scheme and key hash and
//! encodes back to itself; every invalid vector (the pre-D-9 form, truncated, extended, bad checksum, unknown
//! version) does not decode.

use chain_viz::pq::{self, PqCoin};
use serde_json::Value;
use sha2::{Digest, Sha256};

const FILE: &[u8] = include_bytes!("fixtures/pq_address_vectors.json");
const FILE_SHA256: &str = "dbbd1da05d995d659e1e9f8a671197e141c272998722d6cca85cdbdb52b61797";

fn vectors() -> Value {
    assert_eq!(hex::encode(Sha256::digest(FILE)), FILE_SHA256, "pq_address_vectors.json drifted from the node lines' file");
    serde_json::from_slice(FILE).expect("parses")
}

#[test]
fn shared_pq_address_vectors() {
    let v = vectors();
    assert_eq!(v["format"], "ycash-pq-address-vectors-1");
    let valid = v["valid"].as_array().unwrap();
    let invalid = v["invalid"].as_array().unwrap();
    assert_eq!((valid.len(), invalid.len()), (72, 60));
    for c in valid {
        let addr = c["address"].as_str().unwrap();
        let chain = c["network"].as_str().unwrap();
        let coin = match c["coin"].as_str().unwrap() {
            "yec" => PqCoin::Yec,
            "yed" => PqCoin::Yed,
            other => panic!("coin {other}"),
        };
        let scheme = c["scheme"].as_u64().unwrap() as u8;
        let hash: [u8; 32] = hex::decode(c["keyhash"].as_str().unwrap()).unwrap().try_into().unwrap();
        assert_eq!(hex::encode(pq::version(chain, coin, scheme).unwrap()), c["version"].as_str().unwrap(), "{addr}");
        assert_eq!(pq::decode(addr), Some((chain, coin, scheme, hash)), "{addr}");
        assert_eq!(pq::encode(chain, coin, scheme, &hash).as_deref(), Some(addr));
    }
    for c in invalid {
        let addr = c["address"].as_str().unwrap();
        assert_eq!(pq::decode(addr), None, "{addr} ({})", c["reason"]);
    }
}

/// Beta7: Bonsai (scheme 3, quantum spec §2.1a and §4.1a). `pq_bonsai_vectors.json` is a byte-identical copy of
/// ycash6 `src/test/data/pq_bonsai_vectors.json` at `55f5f42b8`.
const BONSAI: &[u8] = include_bytes!("fixtures/pq_bonsai_vectors.json");
const BONSAI_SHA256: &str = "3559a45209da5d471b9454fb88238586d35e7a2e8bfe4319ac4b301377b71a75";
/// Beta7: Falcon multisig (`docs/plans/yellowback-pq-multisig-spec.md`). `pq_multisig_static.json` is a byte-identical
/// copy of ycash6 `src/test/data/pq_multisig_static.json` at `55f5f42b8`.
const MULTISIG: &[u8] = include_bytes!("fixtures/pq_multisig_static.json");
const MULTISIG_SHA256: &str = "d027bf3c0f30b51b6911ba32a015c3419e153c2e0157e626e580c9cb59b211d7";
const CHAINS: [&str; 3] = ["main", "test", "regtest"];

fn pinned(file: &[u8], sha256: &str, format: &str) -> Value {
    assert_eq!(hex::encode(Sha256::digest(file)), sha256, "{format} drifted from its master");
    let v: Value = serde_json::from_slice(file).expect("parses");
    assert_eq!(v["format"], format);
    v
}
fn rows<'a>(v: &'a Value, key: &str) -> &'a Vec<Value> {
    v[key].as_array().unwrap()
}
fn bytes(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().unwrap()).unwrap()
}
/// A block of one transaction with these scriptSigs, as `getblock … 2` gives it.
fn block(script_sigs: &[Vec<u8>]) -> chain_viz::rpc::BlockFull {
    let vin: Vec<Value> = script_sigs.iter().map(|s| serde_json::json!({"scriptSig": {"hex": hex::encode(s)}})).collect();
    serde_json::from_value(serde_json::json!({"hash": "h", "height": 1, "confirmations": 1, "size": 1, "time": 0, "chainwork": "",
        "tx": [{"txid": "a", "vin": vin, "vout": []}]}))
    .unwrap()
}

#[test]
fn bonsai_vectors() {
    let v = pinned(BONSAI, BONSAI_SHA256, "ycash-pq-bonsai-vectors-1");
    for k in rows(&v, "keys") {
        let hash: [u8; 32] = bytes(&k["keyhash"]).try_into().unwrap();
        assert_eq!(pq::pqpkh(&bytes(&k["script"])), Some((pq::SCHEME_BONSAI, hash)));
        for chain in CHAINS {
            let addr = k["addresses"][chain].as_str().unwrap();
            assert_eq!(pq::decode(addr), Some((chain, PqCoin::Yec, pq::SCHEME_BONSAI, hash)), "{addr}");
            assert_eq!(pq::encode(chain, PqCoin::Yec, pq::SCHEME_BONSAI, &hash).as_deref(), Some(addr));
            assert_eq!(pq::decode_multisig(addr), None);
        }
    }
    for c in rows(&v, "invalid_addresses") {
        let addr = c["address"].as_str().unwrap();
        let reason = c["reason"].as_str().unwrap();
        // the form alone cannot tell a network without a Bonsai height: that is the node's answer
        let got = pq::decode(addr).map(|(chain, ..)| chain);
        match reason {
            "no-bonsai-height" => {}
            r if r.starts_with("network-") => assert_ne!(got, c["network"].as_str(), "{addr}"),
            _ => assert_eq!(got, None, "{addr} ({reason})"),
        }
    }
    // every accepted spend is counted, as one block and one by one
    let (mut sigs, mut total) = (Vec::new(), 0u64);
    for s in rows(&v, "spends").iter().filter(|s| s["result"] == "" && s["scriptSig"] != "") {
        let sig = bytes(&s["scriptSig"]);
        assert_eq!(pq::scriptsig_scheme(&sig), Some(pq::SCHEME_BONSAI), "{}", s["name"]);
        assert_eq!(pq::block_pq_bytes(&block(std::slice::from_ref(&sig))), sig.len() as u64, "{}", s["name"]);
        total += sig.len() as u64;
        sigs.push(sig);
    }
    assert_eq!((sigs.len(), total), (15, 14 * 7902 + 7903));
    // the later inputs of a shared-signature group have an empty scriptSig
    sigs.push(vec![]);
    assert_eq!(pq::block_pq_bytes(&block(&sigs)), total);
    // a refused spend whose scriptSig is not a Bonsai stack is not counted
    for s in rows(&v, "spends").iter().filter(|s| s["result"] != "" && s["scriptSig"] != "") {
        let sig = bytes(&s["scriptSig"]);
        if pq::scriptsig_scheme(&sig) != Some(pq::SCHEME_BONSAI) {
            assert_eq!(pq::block_pq_bytes(&block(std::slice::from_ref(&sig))), 0, "{}", s["name"]);
        }
    }
}

#[test]
fn multisig_vectors() {
    let v = pinned(MULTISIG, MULTISIG_SHA256, "ycash-pq-multisig-static-1");
    let push = |s: &mut Vec<u8>, d: &[u8]| {
        match d.len() {
            n @ 1..=75 => s.push(n as u8),
            n @ 76..=255 => s.extend_from_slice(&[0x4c, n as u8]),
            n => s.extend_from_slice(&[0x4d, n as u8, (n >> 8) as u8]),
        }
        s.extend_from_slice(d);
    };
    let spend = |k: usize, policy: &[u8]| {
        let mut s = Vec::new();
        for size in [520, 147, 520, 377].iter().cycle().take(4 * k) {
            push(&mut s, &vec![0x42; *size]);
        }
        push(&mut s, policy);
        s
    };
    let (mut sigs, mut total) = (Vec::new(), 0u64);
    for p in rows(&v, "policies") {
        let hash: [u8; 32] = bytes(&p["policyhash"]).try_into().unwrap();
        let (k, n) = (p["k"].as_u64().unwrap() as usize, p["n"].as_u64().unwrap() as usize);
        assert_eq!(pq::pqmultisig(&bytes(&p["script"])), Some(hash));
        assert_eq!(pq::pqpkh(&bytes(&p["script"])), None);
        assert_eq!(pq::multisig_policy(&bytes(&p["policy"])), Some((k, n)), "{}", p["name"]);
        for chain in CHAINS {
            let addr = p["addresses"][chain].as_str().unwrap();
            assert_eq!(pq::decode_multisig(addr), Some((chain, hash)), "{addr}");
            assert_eq!(pq::encode_multisig(chain, &hash).as_deref(), Some(addr));
            assert_eq!(pq::decode(addr), None, "a policy hash is not a key hash");
        }
        let sig = spend(k, &bytes(&p["policy"]));
        assert_eq!(sig.len() as u64, p["scriptsig_size"].as_u64().unwrap(), "{}", p["name"]);
        assert_eq!(pq::multisig_scriptsig(&sig), Some((k, n)));
        assert_eq!(pq::multisig_scriptsig(&sig[..sig.len() - 1]), None);
        total += sig.len() as u64;
        sigs.push(sig);
    }
    assert_eq!(pq::block_pq_bytes(&block(&sigs)), total);
    let sample = bytes(&rows(&v, "sigops")[0]["scriptSig"]);
    assert_eq!(pq::block_pq_bytes(&block(std::slice::from_ref(&sample))), 3250);
    for p in rows(&v, "invalid_policies") {
        assert_eq!(pq::multisig_policy(&bytes(&p["policy"])), None, "{}", p["reason"]);
    }
    for c in rows(&v, "invalid_addresses") {
        let addr = c["address"].as_str().unwrap();
        assert_ne!(pq::decode_multisig(addr).map(|(chain, _)| chain), c["network"].as_str(), "{addr} ({})", c["reason"]);
        assert_eq!(pq::decode(addr), None, "{addr} ({})", c["reason"]);
    }
}

/// The health check: 15 (beta7) and a 6.25 node (14) are modelled, 8 and 16 are refused, and the UI's own list is the same.
#[test]
fn rpc_versions() {
    use chain_viz::rpc::{KNOWN_RPC_VERSION, MODELLED_RPC_VERSIONS};
    assert_eq!(KNOWN_RPC_VERSION, 15);
    assert!(MODELLED_RPC_VERSIONS.contains(&14) && MODELLED_RPC_VERSIONS.contains(&15));
    assert!(!MODELLED_RPC_VERSIONS.contains(&8) && !MODELLED_RPC_VERSIONS.contains(&16));
    let list = MODELLED_RPC_VERSIONS.map(|v| v.to_string()).join(", ");
    let ui = include_str!("../ui/panels/health.js");
    assert!(ui.contains(&format!("const KNOWN_RPCVERSIONS = [{list}];")), "health.js models other versions than src/rpc.rs");
    // a version outside the list is the warning pill; removing that return would accept 8 and 16
    assert!(ui.contains("KNOWN_RPCVERSIONS.includes(v)"), "health.js no longer tests the modelled list");
    assert!(ui.contains("'warning'"), "health.js no longer warns on an unmodelled rpcversion");
    assert!(!list.split(", ").any(|v| v == "8" || v == "16"), "modelled list includes a refused version");
}
