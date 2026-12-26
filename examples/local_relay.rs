//! A relay on this computer, for trying the app without the internet.
//! Run the app with CLAUDE_LINK_RELAY set to the address this prints.

#[path = "../tests/support/mod.rs"]
mod support;

#[tokio::main]
async fn main() {
    let (_relay, address) = support::Relay::start(47900).await;
    println!("{address}");
    std::future::pending::<()>().await;
}
