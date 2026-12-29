//! The command line.

mod add;
mod doctor;
mod serve;
mod setup;

use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};

use reel_watcher::{
    chat::replies,
    config::Config,
    db::search::SearchQuery,
    saving::files,
    types::{Category, Reel, now},
};

use setup::{build_app, find_account, instagram_client, open_store, zernio_client};

#[derive(Parser)]
#[command(version, about = "Search the Instagram reels you send to your bot")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the bot (the default).
    Serve,
    /// Save a local video or an Instagram link; no Instagram account needed.
    Add {
        #[arg(value_name = "FILE_OR_LINK")]
        file: PathBuf,
        #[arg(long)]
        caption: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    /// Search saved reels.
    Search {
        #[arg(required = true)]
        query: Vec<String>,
    },
    /// List saved reels, newest first.
    List {
        #[arg(long)]
        category: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// Show everything stored about one reel.
    Show { id: i64 },
    /// Delete a reel and its files.
    Delete { id: i64 },
    /// Run a stored reel through processing again.
    Reprocess { id: i64 },
    /// Have messages to the Instagram account delivered to this server.
    Subscribe,
    /// List the people who were let in, and how much each keeps.
    People,
    /// Print the id of the connected Instagram account.
    Whoami,
    /// Check configuration and tools.
    Doctor,
}

pub async fn run(command: Command) -> anyhow::Result<()> {
    if matches!(command, Command::Doctor) {
        return doctor::doctor().await;
    }
    let mut config = Config::from_env()?;
    match command {
        Command::Serve => serve::serve(config).await,
        Command::Add {
            file,
            caption,
            note,
        } => add::add(config, &file, caption, note).await,
        Command::Search { query } => {
            let db = open_store(&config)?;
            let query = query.join(" ");
            let found = db.search(
                &SearchQuery {
                    text: &query,
                    category: None,
                },
                20,
            )?;
            print_reels(&found);
            Ok(())
        }
        Command::List { category, limit } => {
            let db = open_store(&config)?;
            let found = match category {
                None => db.recent(limit, 0)?,
                Some(name) => {
                    let category = Category::parse(&name).context("unknown category")?;
                    db.by_category(category, limit)?
                }
            };
            print_reels(&found);
            Ok(())
        }
        Command::Show { id } => {
            let reel = open_store(&config)?.get_reel(id)?.context("no such reel")?;
            println!("{}", serde_json::to_string_pretty(&reel)?);
            Ok(())
        }
        Command::Delete { id } => {
            let deleted = open_store(&config)?.delete_reel(id)?;
            if deleted.count == 0 {
                bail!("no such reel");
            }
            files::remove_deleted(&config.data_dir, &deleted);
            println!("deleted #{id}");
            Ok(())
        }
        Command::Reprocess { id } => {
            let db = open_store(&config)?;
            let client = instagram_client(&config, &db)?;
            let app = build_app(config, db, client)?;
            add::run_reel(&app, id).await
        }
        Command::People => {
            let people = open_store(&config)?.people()?;
            println!(
                "{} let in by writing, at most {}",
                people.len(),
                config.max_people
            );
            for (sender, joined, reels) in people {
                let days = (now() - joined) / 86_400;
                println!("{sender}  {reels} reels, joined {days} days ago");
            }
            Ok(())
        }
        Command::Subscribe if config.zernio.is_some() => {
            find_account(&mut config).await?;
            let zernio = zernio_client(&config)?.context("Zernio is not configured")?;
            let base = config
                .public_base_url
                .as_deref()
                .context("set PUBLIC_BASE_URL first: messages are delivered to it")?;
            zernio.subscribe(base).await?;
            println!("messages will be delivered to {base}/webhook/zernio");
            Ok(())
        }
        Command::Whoami if config.zernio.is_some() => {
            let zernio = zernio_client(&config)?.context("Zernio is not configured")?;
            let accounts = zernio.accounts().await?;
            if accounts.is_empty() {
                bail!("no Instagram account is connected at Zernio yet");
            }
            for (id, name) in accounts {
                println!("@{name}: ZERNIO_ACCOUNT_ID={id}");
            }
            Ok(())
        }
        Command::Subscribe => {
            let db = open_store(&config)?;
            let client = instagram_client(&config, &db)?.context("Instagram is not configured")?;
            client.subscribe().await?;
            println!("subscribed to message webhooks");
            Ok(())
        }
        Command::Whoami => {
            let db = open_store(&config)?;
            let client = instagram_client(&config, &db)?.context("Instagram is not configured")?;
            let id = client.account_id().await?;
            println!("account id: {id}");
            if config
                .instagram
                .as_ref()
                .and_then(|i| i.account_id.as_deref())
                != Some(id.as_str())
            {
                println!("set IG_ACCOUNT_ID={id} in .env");
            }
            Ok(())
        }
        // Handled above, before the configuration is loaded.
        Command::Doctor => Ok(()),
    }
}

fn print_reels(reels: &[Reel]) {
    if reels.is_empty() {
        println!("nothing found");
    }
    for reel in reels {
        println!("{}\n", replies::entry(reel, now()));
    }
}
