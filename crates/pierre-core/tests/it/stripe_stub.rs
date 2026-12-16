// ABOUTME: A local stand-in for the Stripe API the billing adapter suites drive
// ABOUTME: Serves a price list a test can change, answers every other call from a queue, and keeps each raw request

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use dravr_stripe::StripeClient;
use pierre_core::billing::prices::{CataloguePrice, PriceBook, PriceUsage};
use pierre_core::billing::stripe::StripeProvider;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::spawn;
use tokio::task::JoinHandle;

/// The secret the stub's webhooks are signed with.
pub(crate) const WEBHOOK_SECRET: &str = "whsec_test_stub";

/// An address nothing listens on: a call to it fails as a transport error.
pub(crate) const NOWHERE: &str = "http://127.0.0.1:9";

/// What the stub answers and what it was asked.
#[derive(Default)]
struct Script {
    /// The answer to every `GET /v1/prices`.
    prices: (u16, Value),
    /// The answers to every other call, in order.
    replies: VecDeque<(u16, Value)>,
    /// The price list reads, then the other calls, each as it was received.
    price_reads: usize,
    calls: Vec<String>,
}

/// A running stand-in; it stops when dropped.
pub(crate) struct StripeStub {
    base_url: String,
    script: Arc<Mutex<Script>>,
    server: JoinHandle<()>,
}

impl Drop for StripeStub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl StripeStub {
    /// Serve the catalogue's prices, and answer the other calls with
    /// `replies` in order. A call past the last reply has its connection
    /// closed, which the client reports as a transport error.
    pub(crate) async fn start(replies: Vec<(u16, Value)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let script = Arc::new(Mutex::new(Script {
            prices: (200, price_list(&catalogue_prices())),
            replies: replies.into(),
            ..Script::default()
        }));
        let serving = Arc::clone(&script);
        let server = spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                serve(socket, &serving).await;
            }
        });
        Self {
            base_url,
            script,
            server,
        }
    }

    /// Answer the price list reads with `prices` from now on.
    pub(crate) fn publish(&self, prices: &[Value]) {
        self.script.lock().unwrap().prices = (200, price_list(prices));
    }

    /// Refuse the price list reads with `status` from now on.
    pub(crate) fn refuse_prices(&self, status: u16) {
        self.script.lock().unwrap().prices = (
            status,
            json!({ "error": { "type": "api_error", "message": "refused by the stub" } }),
        );
    }

    /// How many times the price list was read.
    pub(crate) fn price_reads(&self) -> usize {
        self.script.lock().unwrap().price_reads
    }

    /// Every call that did not read the price list, raw, in order.
    pub(crate) fn calls(&self) -> Vec<String> {
        self.script.lock().unwrap().calls.clone()
    }

    /// The one call that did not read the price list.
    pub(crate) fn only_call(&self) -> String {
        let calls = self.calls();
        assert_eq!(calls.len(), 1, "exactly one call was expected: {calls:?}");
        calls.into_iter().next().unwrap()
    }

    /// A provider calling this stub, with no founding coach offer configured.
    pub(crate) fn provider(&self) -> StripeProvider {
        provider_at(&self.base_url, None)
    }

    /// A provider calling this stub, selling founding coaches `promotion_code`.
    pub(crate) fn provider_with(&self, promotion_code: &str) -> StripeProvider {
        provider_at(&self.base_url, Some(promotion_code))
    }
}

/// A provider calling `base_url`.
pub(crate) fn provider_at(base_url: &str, founding_coach: Option<&str>) -> StripeProvider {
    StripeProvider::try_new(
        StripeClient::new("sk_test_stub", WEBHOOK_SECRET).with_base_url(base_url),
        founding_coach.map(str::to_owned),
    )
    .unwrap()
}

/// The Stripe price id the stub publishes under `lookup_key`.
pub(crate) fn price_id(lookup_key: &str) -> String {
    format!("price_{lookup_key}")
}

/// The catalogue's prices as Stripe lists them.
pub(crate) fn catalogue_prices() -> Vec<Value> {
    let book = PriceBook::catalogue().unwrap();
    book.prices
        .iter()
        .map(|price| stripe_price(&book, price))
        .collect()
}

/// `price` as Stripe lists it, every currency an option of it.
fn stripe_price(book: &PriceBook, price: &CataloguePrice) -> Value {
    let options: Map<String, Value> = price
        .amounts
        .iter()
        .map(|(currency, amount)| {
            (
                currency.clone(),
                json!({ "unit_amount": amount, "tax_behavior": book.tax_behavior }),
            )
        })
        .collect();
    let mut recurring = json!({
        "interval": price.interval.as_str(),
        "usage_type": price.usage.as_str(),
    });
    if price.usage == PriceUsage::Metered {
        recurring["meter"] = json!("mtr_replies");
    }
    json!({
        "id": price_id(&price.lookup_key),
        "lookup_key": price.lookup_key,
        "active": true,
        "currency": book.default_currency,
        "unit_amount": price.amounts[&book.default_currency],
        "tax_behavior": book.tax_behavior,
        "currency_options": options,
        "recurring": recurring,
    })
}

/// A one-page Stripe list.
pub(crate) fn price_list(data: &[Value]) -> Value {
    json!({ "object": "list", "has_more": false, "data": data })
}

/// Read one request and answer it from `script`.
async fn serve(mut socket: TcpStream, script: &Mutex<Script>) {
    let request = read_request(&mut socket).await;
    let reply = {
        let mut script = script.lock().unwrap();
        if request.starts_with("GET /v1/prices?") {
            script.price_reads += 1;
            Some(script.prices.clone())
        } else {
            script.calls.push(request);
            script.replies.pop_front()
        }
    };
    let Some((status, body)) = reply else {
        return;
    };
    let body = body.to_string();
    let response = format!(
        "HTTP/1.1 {status} STUB\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
}

/// One whole request: its headers and its `content-length` body.
async fn read_request(socket: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let read = socket.read(&mut chunk).await.unwrap();
        request.extend_from_slice(&chunk[..read]);
        if read == 0 || request_complete(&request) {
            return String::from_utf8(request).unwrap();
        }
    }
}

/// True once the buffer holds the full header block and `content-length` body.
fn request_complete(request: &[u8]) -> bool {
    let text = String::from_utf8_lossy(request);
    let Some(header_end) = text.find("\r\n\r\n") else {
        return false;
    };
    let content_length = text[..header_end]
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    request.len() >= header_end + 4 + content_length
}
