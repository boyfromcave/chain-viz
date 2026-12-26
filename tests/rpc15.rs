// Copyright (c) 2026 The Ycash developers
// Distributed under the MIT software license, see the accompanying
// file LICENSE or https://www.opensource.org/licenses/mit-license.php .

//! Beta7 node RPC shapes (ycash6 `upgrade/pqready`, `doc/yellowback-rpc.md`):
//! `yed_getinfo.rpcversion` 15 is accepted, `getblockchaininfo.pqfeatures` is read when the
//! node sends it and its absence on an older node is not an error, and a `getblock … 2`
//! whose outputs are Bonsai (scheme 3) and Falcon multisig is shown without a crash.
//! The post-quantum vectors are byte-identical copies of ycash6 `src/test/data`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use chain_viz::model::chain::ChainModel;
use chain_viz::model::revenue::RevenueModel;
use chain_viz::model::vault::VaultModel;
use chain_viz::pq::{self, PqCoin};
use chain_viz::rpc::{Block, BlockFull, BlockchainInfo, YedInfo, KNOWN_RPC_VERSION, MODELLED_RPC_VERSIONS};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

const BONSAI: &[u8] = include_bytes!("fixtures/pq_bonsai_vectors.json");
const BONSAI_SHA256: &str = "3559a45209da5d471b9454fb88238586d35e7a2e8bfe4319ac4b301377b71a75";
const MULTISIG: &[u8] = include_bytes!("fixtures/pq_multisig_static.json");
const MULTISIG_SHA256: &str = "d027bf3c0f30b51b6911ba32a015c3419e153c2e0157e626e580c9cb59b211d7";
const ADDRESS: &[u8] = include_bytes!("fixtures/pq_address_vectors.json");
const ADDRESS_SHA256: &str = "dbbd1da05d995d659e1e9f8a671197e141c272998722d6cca85cdbdb52b61797";

const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const BLOCK1: &str = "0000000000000000000000000000000000000000000000000000000000000001";
const CB_TXID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BONSAI_TXID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MS_TXID: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn pin(file: &[u8], sha256: &str, format: &str) -> Value {
    assert_eq!(hex::encode(Sha256::digest(file)), sha256, "{format} drifted from ycash6 src/test/data");
    let v: Value = serde_json::from_slice(file).expect("parses");
    assert_eq!(v["format"], format);
    v
}

fn bonsai() -> Value {
    pin(BONSAI, BONSAI_SHA256, "ycash-pq-bonsai-vectors-1")
}
fn multisig() -> Value {
    pin(MULTISIG, MULTISIG_SHA256, "ycash-pq-multisig-static-1")
}

/// `getblockchaininfo.pqfeatures` as `doc/yellowback-rpc.md` writes it (heights are the doc's example).
fn pqfeatures_full() -> Value {
    json!({
        "peerminimum": 270400,
        "sharedsignatures": { "height": 510400, "useheight": 540000, "nextblock": false },
        "multisig":         { "height": 510400, "useheight": 540000, "nextblock": false, "maxk": 5, "maxn": 16 },
        "bonsai":           { "height": 510400, "useheight": 540000, "nextblock": false }
    })
}

fn blockchaininfo(pqfeatures: Option<Value>) -> Value {
    let mut v = json!({
        "chain": "regtest",
        "blocks": 1,
        "headers": 1,
        "bestblockhash": BLOCK1,
        "difficulty": 1.0,
        "chainwork": "01",
        "upgrades": { "50515231": { "name": "PQReady", "activationheight": 1, "status": "active" } },
        "saplingNoDeposit": { "height": 1, "nextblock": true },
        "consensus": { "chaintip": "50515231", "nextblock": "50515231" }
    });
    if let Some(p) = pqfeatures {
        v["pqfeatures"] = p;
    }
    v
}

/// The documented `pqfeatures` object, or `None` when the node omitted it. A present object
/// that is not the documented shape is an error of the answer, not of an older node.
fn parse_pqfeatures(info: &BlockchainInfo) -> Result<Option<&Map<String, Value>>, String> {
    let Some(v) = info.extra.get("pqfeatures") else { return Ok(None) };
    let obj = v.as_object().ok_or_else(|| "pqfeatures is not an object".to_string())?;
    if !obj.get("peerminimum").map(Value::is_u64).unwrap_or(false) {
        return Err("pqfeatures.peerminimum missing".into());
    }
    for name in ["sharedsignatures", "multisig", "bonsai"] {
        let Some(entry) = obj.get(name) else { continue };
        let e = entry.as_object().ok_or_else(|| format!("pqfeatures.{name} is not an object"))?;
        for k in ["height", "useheight"] {
            if !e.get(k).map(Value::is_u64).unwrap_or(false) {
                return Err(format!("pqfeatures.{name}.{k} missing"));
            }
        }
        if !e.get("nextblock").map(Value::is_boolean).unwrap_or(false) {
            return Err(format!("pqfeatures.{name}.nextblock missing"));
        }
        if name == "multisig" {
            for k in ["maxk", "maxn"] {
                if !e.get(k).map(Value::is_u64).unwrap_or(false) {
                    return Err(format!("pqfeatures.multisig.{k} missing"));
                }
            }
        }
    }
    Ok(Some(obj))
}

fn spk(hex: &str, kind: &str, addresses: Option<&str>) -> Value {
    let mut o = json!({ "asm": "", "hex": hex, "reqSigs": 1, "type": kind });
    if let Some(a) = addresses {
        o["addresses"] = json!([a]);
    }
    o
}

fn vout(n: u32, value: f64, script: Value) -> Value {
    json!({ "value": value, "valueZat": (value * 1e8) as i64, "n": n, "scriptPubKey": script })
}

/// Genesis plus a block whose coinbase pays a Bonsai output, a Bonsai spend, and a Falcon
/// multisig output and spend, all scripts and addresses from the node vectors.
fn beta7_blocks() -> (Value, Value, String, String, String) {
    let b = bonsai();
    let m = multisig();
    let key = &b["keys"][0];
    let bonsai_script = key["script"].as_str().unwrap();
    let bonsai_addr = key["addresses"]["regtest"].as_str().unwrap();
    let spend = b["spends"].as_array().unwrap().iter().find(|s| s["result"] == "" && s["scriptSig"] != "").unwrap();
    let bonsai_sig = spend["scriptSig"].as_str().unwrap();
    let policy = &m["policies"][0];
    let ms_script = policy["script"].as_str().unwrap();
    let ms_addr = policy["addresses"]["regtest"].as_str().unwrap();
    let ms_sig = m["sigops"][0]["scriptSig"].as_str().unwrap();
    let genesis = json!({
        "hash": GENESIS, "height": 0, "confirmations": 2, "size": 200, "time": 1, "chainwork": "01",
        "tx": [{ "txid": "00".repeat(32), "vin": [{ "coinbase": "00" }], "vout": [vout(0, 0.0, json!({"hex": "", "type": "pubkeyhash"}))] }]
    });
    let block = json!({
        "hash": BLOCK1, "height": 1, "confirmations": 1, "size": 20000, "time": 2, "chainwork": "02",
        "previousblockhash": GENESIS,
        "transparentPools": {
            "monitored": true,
            "transparent": { "monitored": true, "chainValueZat": 300_000_000i64 },
            "pools": [
                { "id": "transparent_ecc", "monitored": true, "chainValueZat": 0 },
                { "id": "transparent_pq", "monitored": true, "chainValueZat": 200_000_000i64 },
                { "id": "pq_multisig", "monitored": true, "chainValueZat": 100_000_000i64 }
            ],
            "pq_by_scheme": [
                { "pqscheme": 3, "pqschemename": "Bonsai", "monitored": true, "chainValueZat": 200_000_000i64 }
            ],
            "vault_by_module": []
        },
        "tx": [
            { "txid": CB_TXID, "vin": [{ "coinbase": "01" }], "vout": [
                vout(0, 2.0, spk(bonsai_script, "pqpubkeyhash", Some(bonsai_addr)))
            ]},
            { "txid": BONSAI_TXID, "vin": [{ "txid": CB_TXID, "vout": 0, "scriptSig": { "hex": bonsai_sig } }], "vout": [
                vout(0, 1.0, spk(ms_script, "pqmultisig", Some(ms_addr))),
                vout(1, 0.9, spk(bonsai_script, "pqpubkeyhash", None))
            ]},
            { "txid": MS_TXID, "vin": [{ "txid": BONSAI_TXID, "vout": 0, "scriptSig": { "hex": ms_sig } }], "vout": [
                vout(0, 0.9, spk(ms_script, "pqmultisig", Some(ms_addr)))
            ]}
        ]
    });
    (genesis, block, bonsai_addr.to_string(), ms_addr.to_string(), hex::encode(pq::pqpkh(&hex::decode(bonsai_script).unwrap()).unwrap().1))
}

/// Byte lengths of the Bonsai spend and the Falcon multisig spend taken from the node vectors.
fn fixture_scriptsig_bytes() -> (u64, u64) {
    let b = bonsai();
    let m = multisig();
    let bonsai_sig = b["spends"].as_array().unwrap().iter().find(|s| s["result"] == "" && s["scriptSig"] != "").unwrap()["scriptSig"].as_str().unwrap();
    let ms_sig = m["sigops"][0]["scriptSig"].as_str().unwrap();
    ((bonsai_sig.len() / 2) as u64, (ms_sig.len() / 2) as u64)
}

fn header_of(full: &Value) -> Value {
    let tx: Vec<Value> = full["tx"].as_array().unwrap().iter().map(|t| t["txid"].clone()).collect();
    json!({
        "hash": full["hash"], "height": full["height"], "confirmations": full["confirmations"],
        "size": full["size"], "time": full["time"], "chainwork": full["chainwork"],
        "tx": tx, "previousblockhash": full.get("previousblockhash").cloned().unwrap_or(Value::Null)
    })
}

#[test]
fn fixtures_are_the_ycash6_vectors() {
    let _ = bonsai();
    let _ = multisig();
    pin(ADDRESS, ADDRESS_SHA256, "ycash-pq-address-vectors-1");
}

/// rpcversion 15 (beta7) is modelled: the typed `yed_getinfo` parses it, and the UI list matches.
#[test]
fn rpcversion_15_accepted() {
    assert_eq!(KNOWN_RPC_VERSION, 15);
    assert!(MODELLED_RPC_VERSIONS.contains(&15));
    let info: YedInfo = serde_json::from_value(json!({
        "enabled": true, "rpcversion": 15, "height": 1, "blockhash": BLOCK1, "healthy": true,
        "upgrade": { "name": "Vault", "branchId": "6d5b7a31", "status": "active", "activationHeight": 1, "attestorSetId": "", "claimDelay": 10, "height": 1 }
    }))
    .expect("rpcversion 15 yed_getinfo parses");
    assert_eq!(info.rpcversion, 15);
    assert!(MODELLED_RPC_VERSIONS.contains(&info.rpcversion));
    let older: YedInfo = serde_json::from_value(json!({
        "enabled": true, "rpcversion": 14, "height": 1, "blockhash": BLOCK1, "healthy": true
    }))
    .unwrap();
    assert_eq!(older.rpcversion, 14);
    assert!(MODELLED_RPC_VERSIONS.contains(&older.rpcversion));
    let ui = include_str!("../ui/panels/health.js");
    assert!(ui.contains("const KNOWN_RPCVERSIONS = [9, 10, 11, 12, 13, 14, 15];"));
}

/// `getblockchaininfo.pqfeatures` of the RPC doc: the full object, the peer-minimum-only object,
/// a missing Bonsai entry, and an older node that omits the object.
#[test]
fn pqfeatures_parsed_and_absent_on_older_node() {
    let full: BlockchainInfo = serde_json::from_value(blockchaininfo(Some(pqfeatures_full()))).expect("beta7 getblockchaininfo");
    assert_eq!((full.chain.as_str(), full.blocks, full.bestblockhash.as_str()), ("regtest", 1, BLOCK1));
    let feat = parse_pqfeatures(&full).unwrap().expect("pqfeatures present");
    assert_eq!(feat["peerminimum"], json!(270400));
    assert_eq!(feat["sharedsignatures"]["nextblock"], json!(false));
    assert_eq!(feat["multisig"]["maxk"], json!(5));
    assert_eq!(feat["multisig"]["maxn"], json!(16));
    assert_eq!(feat["bonsai"]["useheight"], json!(540000));
    assert!(full.extra.contains_key("saplingNoDeposit"));

    let only_peer: BlockchainInfo = serde_json::from_value(blockchaininfo(Some(json!({ "peerminimum": 0 })))).unwrap();
    let feat = parse_pqfeatures(&only_peer).unwrap().expect("object present");
    assert!(feat.get("bonsai").is_none() && feat.get("multisig").is_none());

    let no_bonsai = {
        let mut p = pqfeatures_full();
        p.as_object_mut().unwrap().remove("bonsai");
        p
    };
    let partial: BlockchainInfo = serde_json::from_value(blockchaininfo(Some(no_bonsai))).unwrap();
    let feat = parse_pqfeatures(&partial).unwrap().unwrap();
    assert!(feat.get("bonsai").is_none() && feat.get("multisig").is_some());

    // Older node (rpcversion 14 / no PQREADY height): the object is absent, and that is not an error.
    let old: BlockchainInfo = serde_json::from_value(blockchaininfo(None)).expect("older getblockchaininfo still parses");
    assert_eq!(old.chain, "regtest");
    assert!(parse_pqfeatures(&old).unwrap().is_none());
    assert!(!old.extra.contains_key("pqfeatures"));
}

/// A `getblock … 2` with Bonsai and Falcon multisig outputs: parse, name the payees, count the
/// signature bytes, read `transparentPools`, feed the chain / revenue / vault models, serialize.
#[test]
fn bonsai_and_falcon_multisig_block_displayed() {
    let (_genesis, block, bonsai_addr, ms_addr, _) = beta7_blocks();
    let full: BlockFull = serde_json::from_value(block.clone()).expect("getblock 2 with Bonsai and multisig");
    assert_eq!(full.tx.len(), 3);
    let header: Block = serde_json::from_value(header_of(&block)).unwrap();
    assert_eq!(header.tx.len(), 3);

    let bonsai_hex = full.tx[0].vout[0].script_pub_key["hex"].as_str().unwrap();
    let (scheme, hash) = pq::pqpkh(&hex::decode(bonsai_hex).unwrap()).expect("Bonsai TX_PQPKH");
    assert_eq!(scheme, pq::SCHEME_BONSAI);
    assert_eq!(pq::scheme_name(scheme), Some("Bonsai"));
    assert_eq!(pq::decode(&bonsai_addr), Some(("regtest", PqCoin::Yec, pq::SCHEME_BONSAI, hash)));

    let ms_hex = full.tx[1].vout[0].script_pub_key["hex"].as_str().unwrap();
    let policy = pq::pqmultisig(&hex::decode(ms_hex).unwrap()).expect("TX_PQMULTISIG");
    assert_eq!(pq::decode_multisig(&ms_addr), Some(("regtest", policy)));

    let (bonsai_sig_bytes, ms_sig_bytes) = fixture_scriptsig_bytes();
    let pq_bytes = pq::block_pq_bytes(&full);
    assert_eq!(pq_bytes, bonsai_sig_bytes + ms_sig_bytes, "pq_bytes is the Bonsai scriptSig plus the multisig scriptSig");
    let mut without_ms = block.clone();
    without_ms["tx"][2]["vin"] = json!([]);
    let dropped: BlockFull = serde_json::from_value(without_ms).expect("block with the multisig input dropped");
    let dropped_bytes = pq::block_pq_bytes(&dropped);
    assert_ne!(dropped_bytes, pq_bytes, "dropping the multisig input changes the total");
    assert_eq!(dropped_bytes, bonsai_sig_bytes);

    let pools = chain_viz::pools::transparent_pools(&full.extra).expect("transparentPools");
    assert_eq!(pools.pools.get("pq_multisig"), Some(&100_000_000));
    assert_eq!(pools.pq_by_scheme.iter().find(|p| p.name == "Bonsai").map(|p| p.zat), Some(200_000_000));

    let mut revenue = RevenueModel::new(100);
    revenue.set_chain("regtest");
    revenue.set_subsidy(1, &serde_json::from_value(json!({"miner": 2.0, "founders": 0.0})).unwrap());
    let _ = revenue.on_block(&full, &[]);
    let miner = revenue.block(1).and_then(|b| b.miner.clone()).expect("coinbase names a miner");
    assert_eq!(miner, bonsai_addr, "the node-spelled Bonsai address is the miner");
    // hex-only Bonsai output: no Bonsai height on this encoding path, so the key hash is shown
    let unnamed = revenue.address_of(&full.tx[1].vout[1].script_pub_key).unwrap();
    assert!(unnamed.starts_with("pqkeyid:03"), "{unnamed}");
    assert_eq!(revenue.address_of(&full.tx[1].vout[0].script_pub_key).as_deref(), Some(ms_addr.as_str()));

    let mut vault = VaultModel::default();
    vault.set_chain("regtest");
    let _ = vault.on_block(&full);

    let mut chain = ChainModel::new(100);
    let genesis_header: Block = serde_json::from_value(header_of(&json!({
        "hash": GENESIS, "height": 0, "confirmations": 2, "size": 200, "time": 1, "chainwork": "01",
        "tx": [{ "txid": "00".repeat(32) }]
    })))
    .unwrap();
    chain.on_new_head("0", &[genesis_header, header], 0.0);
    if let Some(info) = chain.block_mut(BLOCK1) {
        info.pq_bytes = Some(pq_bytes);
        info.transparent_pools = Some(pools);
    }
    let snap = chain.snapshot(200);
    let shown = serde_json::to_value(&snap).expect("snapshot serializes");
    let tip = shown["main"].as_array().unwrap().last().unwrap();
    assert_eq!(tip["hash"], BLOCK1);
    assert_eq!(tip["pqBytes"], json!(pq_bytes));
    assert_eq!(tip["transparentPools"]["pools"]["pq_multisig"], json!(100_000_000));
    let revenue_json = revenue.query(1, 1, "block", &|_| None, &[], &[]);
    assert_eq!(revenue_json["groups"][0]["miner"], json!(bonsai_addr));
}

// ---- live display: chain-viz against a mock beta7 (and older) node ----

struct Mock {
    url: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn method_not_found() -> Value {
    json!({ "result": null, "error": { "code": -32601, "message": "Method not found" }, "id": "chain-viz" })
}
fn ok(result: Value) -> Value {
    json!({ "result": result, "error": null, "id": "chain-viz" })
}

fn serve_rpc(beta7: bool) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(false).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let (genesis, block, _, _, _) = beta7_blocks();
    let thread = thread::spawn(move || {
        listener.set_nonblocking(true).ok();
        while !stop2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let genesis = genesis.clone();
                    let block = block.clone();
                    thread::spawn(move || handle_rpc(stream, beta7, &genesis, &block));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
    });
    Mock { url: format!("http://{}", addr), stop, thread: Some(thread) }
}

fn handle_rpc(mut stream: TcpStream, beta7: bool, genesis: &Value, block: &Value) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => return,
        }
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&buf[..pos]);
            let len = header.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
            if buf.len() >= pos + 4 + len {
                let body = &buf[pos + 4..pos + 4 + len];
                let req: Value = serde_json::from_slice(body).unwrap_or(json!({}));
                let method = req["method"].as_str().unwrap_or("");
                let params = req.get("params").cloned().unwrap_or(json!([]));
                let reply = rpc_reply(beta7, method, &params, genesis, block);
                let bytes = serde_json::to_vec(&reply).unwrap();
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
                let _ = stream.write_all(&bytes);
                return;
            }
        }
        if buf.len() > 1_000_000 {
            return;
        }
    }
}

fn rpc_reply(beta7: bool, method: &str, params: &Value, genesis: &Value, block: &Value) -> Value {
    match method {
        "getblockchaininfo" => {
            let features = if beta7 { Some(pqfeatures_full()) } else { None };
            ok(blockchaininfo(features))
        }
        "getbestblockhash" => ok(json!(BLOCK1)),
        "getblockhash" => {
            let h = params.get(0).and_then(Value::as_u64).unwrap_or(0);
            ok(json!(if h == 0 { GENESIS } else { BLOCK1 }))
        }
        "getblock" => {
            let hash = params.get(0).and_then(Value::as_str).unwrap_or("");
            let verbosity = params.get(1).and_then(Value::as_u64).unwrap_or(1);
            let full = if hash == GENESIS { genesis } else { block };
            if verbosity >= 2 {
                ok(full.clone())
            } else {
                ok(header_of(full))
            }
        }
        "getchaintips" => ok(json!([{ "height": 1, "hash": BLOCK1, "branchlen": 0, "status": "active" }])),
        "getrawmempool" => ok(json!({})),
        "getmempoolinfo" => ok(json!({ "size": 0, "bytes": 0 })),
        "getblocksubsidy" => ok(json!({ "miner": 2.0, "founders": 0.0 })),
        "yed_getinfo" => ok(json!({
            "enabled": true,
            "rpcversion": if beta7 { 15 } else { 14 },
            "height": 1, "blockhash": BLOCK1, "healthy": true, "chainHeight": 1,
            "upgrade": { "name": "Vault", "branchId": "6d5b7a31", "status": "active", "activationHeight": 1, "attestorSetId": "", "claimDelay": 10, "height": 1 }
        })),
        "yed_getstats" => ok(json!({ "height": 1 })),
        "yed_getstatehash" => ok(json!({ "height": 1, "blockhash": BLOCK1, "statehash": "00".repeat(32) })),
        "yed_gethistory" | "yed_listminers" | "yed_listattestors" | "yed_listclaimable" | "yed_listvaults" => ok(json!([])),
        "yed_getprice" => ok(json!({})),
        "yed_getactivation" => ok(json!({ "name": "Vault", "branchId": "6d5b7a31", "status": "active", "activationHeight": 1, "attestorSetId": "", "claimDelay": 10, "height": 1 })),
        "yed_gettag" => ok(json!({ "found": false })),
        "yed_getblockverdict" => ok(json!({ "blockInvalid": false, "verdict": "ok", "reason": "", "transactions": [] })),
        "vault_getinfo" => ok(json!({
            "branchid": "6d5b7a31", "activationheight": 1, "active": true, "height": 1,
            "dbtip": { "hash": BLOCK1, "height": 1 }, "sets": 0, "vaults": 0, "intents": 0,
            "lockedvalue": 0.0, "statehash": "00".repeat(32), "attestorsetid": null, "moduleactive": false
        })),
        "set_list" | "vault_list" => ok(json!([])),
        "set_getinfo" => method_not_found(),
        _ => method_not_found(),
    }
}

fn spawn_viz(node: &str) -> (std::process::Child, String, thread::JoinHandle<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_chain-viz"))
        .args(["--nodes", node, "--rpcuser", "u", "--rpcpassword", "p", "--listen", "127.0.0.1:0", "--poll", "0.2", "--log", "warn"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn chain-viz");
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let log = thread::spawn(move || {
        let mut s = String::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            s.push_str(&line);
            s.push('\n');
        }
        s
    });
    let mut base = String::new();
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Some(url) = line.strip_prefix("listening on ") {
            base = url.trim().to_string();
            break;
        }
    }
    assert!(!base.is_empty(), "no listening line");
    (child, base, log)
}

/// The first poll publishes the tip before `yed_getinfo` is stored and before the node is marked
/// up, so wait until the node is up and the yellowback view has the mock's rpcversion.
fn wait_ready(base: &str, rpcversion: u64) -> Value {
    let client = reqwest::blocking::Client::new();
    let start = Instant::now();
    loop {
        let snap = client.get(format!("{base}/api/snapshot")).send().ok().and_then(|r| r.json::<Value>().ok());
        let health = client.get(format!("{base}/api/health")).send().ok().and_then(|r| r.json::<Value>().ok());
        let yb = client.get(format!("{base}/api/yellowback")).send().ok().and_then(|r| r.json::<Value>().ok());
        let vaults = client.get(format!("{base}/api/vaults")).send().ok().and_then(|r| r.json::<Value>().ok());
        if let (Some(snap), Some(health), Some(yb), Some(vaults)) = (snap.as_ref(), health.as_ref(), yb.as_ref(), vaults.as_ref()) {
            if snap["chain"]["majority"]["height"] == json!(1) && health["ok"] == json!(true) && yb["yedInfo"]["0"]["rpcversion"] == json!(rpcversion) && vaults["info"].is_object() {
                return snap.clone();
            }
        }
        if start.elapsed() > Duration::from_secs(15) {
            panic!("chain-viz did not come up on the mock at {base}; health={health:?} yedInfo={:?} vaults={vaults:?} snap={snap:?}", yb.as_ref().map(|v| &v["yedInfo"]));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn ui_smoke(base: &str) {
    let status = Command::new("node").args(["qa/ui-smoke.mjs", base]).current_dir(env!("CARGO_MANIFEST_DIR")).status().expect("node qa/ui-smoke.mjs");
    assert!(status.success(), "ui-smoke failed against {base}");
}

fn stop_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// The running UI and API show a beta7 chain whose blocks hold Bonsai and Falcon multisig outputs.
#[test]
fn live_beta7_blocks_displayed_without_crash() {
    let mock = serve_rpc(true);
    let (mut child, base, _log) = spawn_viz(&mock.url);
    let snap = wait_ready(&base, 15);
    let (_, _, bonsai_addr, ms_addr, _) = beta7_blocks();
    let tip = snap["chain"]["main"].as_array().unwrap().last().unwrap();
    assert_eq!(tip["hash"], BLOCK1);
    assert!(tip["pqBytes"].as_u64().unwrap_or(0) > 0, "pqBytes shown: {tip}");
    assert_eq!(tip["transparentPools"]["pools"]["pq_multisig"], json!(100_000_000));
    let health: Value = reqwest::blocking::get(format!("{base}/api/health")).unwrap().json().unwrap();
    assert_eq!(health["ok"], json!(true));
    let yb: Value = reqwest::blocking::get(format!("{base}/api/yellowback")).unwrap().json().unwrap();
    assert_eq!(yb["yedInfo"]["0"]["rpcversion"], json!(15));
    let revenue: Value = reqwest::blocking::get(format!("{base}/api/revenue?by=block")).unwrap().json().unwrap();
    let miner = revenue["groups"].as_array().and_then(|g| g.iter().find(|r| r["height"] == json!(1))).and_then(|r| r["miner"].as_str()).unwrap_or("");
    assert_eq!(miner, bonsai_addr, "revenue names the Bonsai miner: {revenue}");
    let _ = ms_addr;
    ui_smoke(&base);
    stop_child(&mut child);
}

/// An older node with no `pqfeatures` and rpcversion 14 still comes up and shows the same blocks.
#[test]
fn live_older_node_without_pqfeatures() {
    let mock = serve_rpc(false);
    let (mut child, base, _log) = spawn_viz(&mock.url);
    let snap = wait_ready(&base, 14);
    assert_eq!(snap["chain"]["majority"]["height"], json!(1));
    let yb: Value = reqwest::blocking::get(format!("{base}/api/yellowback")).unwrap().json().unwrap();
    assert_eq!(yb["yedInfo"]["0"]["rpcversion"], json!(14));
    ui_smoke(&base);
    stop_child(&mut child);
}
