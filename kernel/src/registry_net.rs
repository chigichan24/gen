//! The official Function registry, read over gen's own HTTPS.
//!
//! A registry is a directory of static files (docs/registry.md), so this
//! is two kinds of GET: the index, and the bundles it names. Nothing here
//! judges a bundle; `registry::check` does, as for one the host brought.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use gen_https::{Request, Url};
use serde_json::Value;

/// The registry gen asks over its own network (docs/registry.md).
#[cfg(not(feature = "test-network"))]
const SOURCE: &str = "https://raw.githubusercontent.com/chigichan24/gen-registry/main";
/// A server of tools/network_check.py's.
#[cfg(feature = "test-network")]
const SOURCE: &str = env!("GEN_TEST_REGISTRY");
/// Bundles looked at for one Function, newest first.
const MAX_BUNDLES: usize = 4;
/// An index or a bundle at most.
const MAX_FILE: usize = 512 * 1024;

/// The server `fetch` talks to, as the user allows it.
pub fn origin() -> String {
    Url::parse(SOURCE).expect("a constant").origin()
}

/// The bundles the registry has for `id`, as JSON text, newest first, over
/// gen's own network. The caller has the user's permission for `origin`.
/// The server sees which bundle is taken, but no name of a Function that
/// it does not have: the index is read whole and searched here.
pub fn fetch(id: &str) -> Result<Vec<String>, String> {
    let index: Value = serde_json::from_str(&file("index.json")?).map_err(|e| format!("its index is not JSON: {e}"))?;
    if index["format"] != "gen-registry/1" {
        return Err(String::from("its index is not gen-registry/1"));
    }
    let digests = index["functions"][id].as_array().into_iter().flatten().filter_map(Value::as_str);
    let mut bundles = Vec::new();
    // A digest becomes part of a URL: nothing but a digest may.
    for digest in digests.filter(|d| is_digest(d)).take(MAX_BUNDLES) {
        match file(&format!("functions/{digest}.json")) {
            Ok(b) => bundles.push(b),
            Err(e) => crate::println!("gen: registry: could not fetch a bundle for {id}: {e}"),
        }
    }
    Ok(bundles)
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn file(path: &str) -> Result<String, String> {
    let url = Url::parse(&format!("{SOURCE}/{path}")).map_err(|e| String::from(e.message()))?;
    let answer = crate::net::fetch(&Request::get(&url, MAX_FILE)).map_err(|e| e.0)?;
    if answer.status != 200 {
        return Err(format!("the server answered {}", answer.status));
    }
    if answer.truncated {
        return Err(String::from("the file is too long"));
    }
    String::from_utf8(answer.body).map_err(|_| String::from("the file is not text"))
}
