mod a2a;
mod artifacts;
mod collaboration;
mod config;
mod daemon;
mod discovery;
mod engine;
mod gateway;
mod jobs;
mod mcp;
mod model;
mod onboarding;
mod pairing;
mod runtime;
mod store;
mod terminal;
mod workspace;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "fabric",
    version,
    about = "Bidirectional coding-agent collaboration"
)]
struct Cli {
    #[arg(long, global = true, default_value_os_t = onboarding::default_dir())]
    data_dir: PathBuf,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Create a device identity, private local token, and configuration.
    Init {
        #[arg(long)]
        name: String,
        #[arg(long, default_value_t = 7800)]
        port: u16,
    },
    /// Print this device's public identity. Safe to share when pairing.
    Identity,
    /// Set up this computer without opening the desktop app.
    Setup,
    /// Switch an existing device to HTTPS A2A; exchange fresh codes on both PCs.
    UpgradeA2a,
    /// Exchange pairing codes from the terminal.
    Pair,
    /// Run the peer daemon until interrupted.
    Serve,
    /// Serve MCP tools over stdio; connect this command to your agent.
    Mcp,
    /// Extended collaboration action, with a JSON argument object.
    Fabric {
        action: String,
        #[arg(default_value = "{}")]
        args: String,
        #[arg(long)]
        human: bool,
    },
    /// List collaboration requests and access grants through the human interface.
    Approvals,
    /// Approve an exact collaboration request after reviewing `fabric approvals`.
    Approve {
        collaboration_id: String,
    },
    /// Decline a collaboration request.
    Deny {
        collaboration_id: String,
    },
    /// Pause, resume, end access, or stop a collaboration.
    Access {
        collaboration_id: String,
        #[arg(value_parser=["pause","resume","end","stop"])]
        mode: String,
    },
    Status,
    Peers,
    Tasks,
    Delegate {
        #[arg(long)]
        peer: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        objective: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    Task {
        task_id: String,
    },
    Events {
        #[arg(long)]
        after: Option<i64>,
        #[arg(long)]
        task_id: Option<String>,
    },
    Message {
        task_id: String,
        text: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    Cancel {
        task_id: String,
    },
    /// Send a JSON command to the local daemon (useful for scripts).
    Rpc {
        json: String,
    },
}
#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "fabric=info,agent_fabric=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let mut human = false;
    let command = match cli.command {
        Action::Fabric {
            action,
            args,
            human: control,
        } => {
            human = control;
            model::Command::Fabric {
                action,
                args: serde_json::from_str(&args)?,
            }
        }
        Action::Init { name, port } => {
            let id = config::init(&cli.data_dir, name, port)?;
            println!(
                "{}",
                serde_json::json!({"peer_id":id,"config":cli.data_dir.join("config.toml")})
            );
            return Ok(());
        }
        Action::UpgradeA2a => {
            onboarding::upgrade_a2a(&cli.data_dir).await?;
            return Ok(());
        }
        Action::Identity => {
            let (config, key) = config::load(&cli.data_dir)?;
            println!(
                "{}",
                serde_json::json!({"name":config.name,"peer_id":key.public().to_peer_id().to_string(),"transport":config.transport,"a2a":if config.transport=="a2a" {Some(a2a::endpoint(&cli.data_dir,&config)?)}else{None}})
            );
            return Ok(());
        }
        Action::Setup => return onboarding::setup(&cli.data_dir).await,
        Action::Pair => return onboarding::pair(&cli.data_dir).await,
        Action::Serve => return daemon::serve(cli.data_dir).await,
        Action::Mcp => return mcp::serve(cli.data_dir).await,
        Action::Approvals => {
            human = true;
            model::Command::Fabric {
                action: "collaboration_list".into(),
                args: serde_json::json!({}),
            }
        }
        Action::Approve {
            ref collaboration_id,
        }
        | Action::Deny {
            ref collaboration_id,
        } => {
            human = true;
            let token = std::fs::read_to_string(cli.data_dir.join("human.token"))?;
            let v = daemon::call(
                &cli.data_dir,
                Some(&token),
                &model::Command::Fabric {
                    action: "collaboration_status".into(),
                    args: serde_json::json!({"collaboration_id":collaboration_id}),
                },
            )
            .await?;
            model::Command::Fabric {
                action: "collaboration_decide".into(),
                args: serde_json::json!({"collaboration_id":collaboration_id,"digest":v["grant"]["digest"],"decision":if matches!(cli.command,Action::Approve{..}){"approve"}else{"deny"}}),
            }
        }
        Action::Access {
            collaboration_id,
            mode,
        } => {
            human = true;
            model::Command::Fabric {
                action: "collaboration_control".into(),
                args: serde_json::json!({"collaboration_id":collaboration_id,"mode":mode}),
            }
        }
        Action::Status => model::Command::Status,
        Action::Peers => model::Command::Peers,
        Action::Tasks => model::Command::Tasks,
        Action::Delegate {
            peer,
            project,
            objective,
            request_id,
        } => model::Command::Delegate {
            peer,
            project,
            objective,
            request_id,
        },
        Action::Task { task_id } => model::Command::Task { task_id },
        Action::Events { after, task_id } => model::Command::Events { after, task_id },
        Action::Message {
            task_id,
            text,
            request_id,
        } => model::Command::Message {
            task_id,
            text,
            request_id,
        },
        Action::Cancel { task_id } => model::Command::Cancel { task_id },
        Action::Rpc { json } => serde_json::from_str(&json)?,
    };
    let token = if human {
        Some(std::fs::read_to_string(cli.data_dir.join("human.token"))?)
    } else {
        None
    };
    println!(
        "{}",
        serde_json::to_string_pretty(
            &daemon::call(&cli.data_dir, token.as_deref(), &command).await?
        )?
    );
    Ok(())
}
