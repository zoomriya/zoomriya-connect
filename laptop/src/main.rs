//! `zoomriya-laptop`: the laptop app from the command line, for tests and
//! for laptops without a desktop.
//!
//! ```text
//! zoomriya-laptop pair CODE      pair at home with the code Box Desktop shows
//! zoomriya-laptop run [--no-open] connect, and serve the box to the browser
//! zoomriya-laptop status         paired or not
//! zoomriya-laptop check-tor      reach the box only through its relay over Tor
//! zoomriya-laptop check-nostr    reach the box only by Nostr and STUN: no Tor
//! zoomriya-laptop check-address  this network's public address, by STUN
//! zoomriya-laptop forget         forget the box
//! ```

use std::process::ExitCode;

use anyhow::Result;
use zoomriya_laptop::{
    serve::{PORT, Site},
    store::{Store, default_dir},
};
use zoomriya_punch::Seen;

const USAGE: &str = "usage: zoomriya-laptop (pair CODE | run [--no-open] | status | check-tor | check-nostr | check-address | untrust | forget)";

#[tokio::main]
async fn main() -> ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(zoomriya_laptop::LOG));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
    zoomriya_laptop::use_crypto();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["pair", code] => pair(code).await,
        ["run"] => run(true).await,
        ["run", "--no-open"] => run(false).await,
        ["status"] => status(),
        ["check-tor"] => check_tor().await,
        ["check-nostr"] => check_nostr().await,
        ["check-address"] => check_address().await,
        ["untrust"] => store().map(|s| zoomriya_laptop::trust::remove(&s)),
        ["forget"] => forget().await,
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn store() -> Result<Store> {
    Ok(Store::new(default_dir()?))
}

async fn pair(code: &str) -> Result<()> {
    let s = store()?;
    if s.paired()?.is_some() {
        anyhow::bail!("This laptop is already paired. Run `zoomriya-laptop forget` first.");
    }
    zoomriya_laptop::pair_at_home(&s, code).await?;
    println!("Paired. Run `zoomriya-laptop run` to open ZOOMRIYA.");
    Ok(())
}

async fn run(open: bool) -> Result<()> {
    let s = store()?;
    let (client, server) = zoomriya_laptop::server(&s, PORT).await?;
    // Connect now, so the first page opens at once.
    if let Err(e) = client.connection().await {
        eprintln!("The box cannot be reached yet ({e:#}). Still trying.");
    }
    let url = server.launch_url(Site::Apps, "/")?;
    println!("Open ZOOMRIYA: {url}");
    println!(
        "Box Desktop:   http://{}:{PORT}/",
        zoomriya_laptop::serve::DESKTOP_HOST
    );
    if open {
        zoomriya_laptop::open_in_browser(&url)?;
    }
    tokio::select! {
        r = server.run() => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

fn status() -> Result<()> {
    match store()?.paired()? {
        Some(b) => println!("Paired with the box {}", b.key),
        None => println!("Not paired"),
    }
    Ok(())
}

fn in_words(seen: Option<Seen>) -> String {
    match seen {
        Some(Seen::At(a)) => {
            format!("This network's public address: {a}, the same for every destination.")
        }
        Some(Seen::Strict(ip)) => format!(
            "This network's public address: {ip}, with a new port for every destination. \
             Over IPv4, a direct path only if the ports count up."
        ),
        None => "This network's public IPv4 address was not found.".into(),
    }
}

async fn check_nostr() -> Result<()> {
    let start = std::time::Instant::now();
    let (reached, seen) = zoomriya_laptop::check_nostr(&store()?).await?;
    println!("{}", in_words(seen));
    let at = reached?;
    println!(
        "Reached the box directly by Nostr and STUN in {:.1} s: {at}.",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

async fn check_address() -> Result<()> {
    let (answers, seen) = zoomriya_punch::check().await;
    println!("{answers} servers answered. {}", in_words(seen));
    Ok(())
}

async fn check_tor() -> Result<()> {
    let c = zoomriya_laptop::check_tor(&store()?, std::time::Duration::from_secs(30)).await?;
    println!(
        "Reached the box through Tor in {:.1} s.",
        c.connected_in.as_secs_f64()
    );
    println!("{}", in_words(c.seen));
    match c.direct_after {
        Some(d) => println!(
            "Moved to a direct path {:.1} s later: {}.",
            d.as_secs_f64(),
            c.direct_to.unwrap_or_default()
        ),
        None => println!("Still through Tor after 30 s: no direct path found."),
    }
    Ok(())
}

async fn forget() -> Result<()> {
    if zoomriya_laptop::unpair(&store()?, None).await? {
        println!("Forgotten, here and on the box.");
    } else {
        println!(
            "Forgotten here. The box could not be reached: remove this laptop in Box Desktop, Control Panel › Devices."
        );
    }
    Ok(())
}
