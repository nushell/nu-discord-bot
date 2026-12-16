mod channels;
mod message;
mod sandbox;

use std::env;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serenity::all::{
    ActionRowComponent, Client, Command, CommandInteraction, CommandOptionType, Context,
    CreateActionRow, CreateAllowedMentions, CreateCommand, CreateCommandOption, CreateInputText,
    CreateInteractionResponse, CreateInteractionResponseFollowup, CreateInteractionResponseMessage,
    CreateModal, EditInteractionResponse, EventHandler, GatewayIntents, InputTextStyle,
    Interaction, ModalInteraction, Ready,
};
use serenity::async_trait;
use serenity::builder::Builder;
use serenity::model::channel::{ChannelType, PartialChannel};
use serenity::model::id::ChannelId;
use tokio::sync::Semaphore;

use channels::Channels;
use message::{MAX_MESSAGES, extract_code, format_reply};
use sandbox::{EvalError, Limits, Sandbox};

const COMMAND_NAME: &str = "nu";
const CODE_OPTION: &str = "code";
const MODAL_ID: &str = "nu-code";
/// Discord's limit for a text box in a modal.
const MAX_CODE_CHARS: u16 = 4000;

/// The `/nu` command, as registered with Discord.
fn nu_command() -> CreateCommand {
    CreateCommand::new(COMMAND_NAME)
        .description("Run Nushell code in a sandbox")
        .add_option(
            CreateCommandOption::new(
                CommandOptionType::String,
                CODE_OPTION,
                "The code to run. Leave it out to get a box for several lines.",
            )
            .required(false)
            .max_length(MAX_CODE_CHARS),
        )
}

/// Slash command options are a single line, so `/nu` without code opens this
/// instead.
fn code_modal() -> CreateModal {
    CreateModal::new(MODAL_ID, "Run Nushell").components(vec![CreateActionRow::InputText(
        CreateInputText::new(InputTextStyle::Paragraph, "Nushell code", CODE_OPTION)
            .placeholder("open data/people.csv\n| where age > 30\n| sort-by age")
            .required(true)
            .max_length(MAX_CODE_CHARS),
    )])
}

struct Handler {
    sandbox: Sandbox,
    limits: Limits,
    /// The most messages one reply may take.
    max_messages: usize,
    /// Where `/nu` works.
    channels: Channels,
    /// Caps how many evaluations run at once, so a burst of commands can't
    /// spawn an unbounded number of busy threads.
    permits: Arc<Semaphore>,
    /// `ready` fires again after a reconnect; register the command only once.
    registered: AtomicBool,
}

impl Handler {
    async fn run(&self, code: &str) -> Result<String, EvalError> {
        let Ok(_permit) = self.permits.acquire().await else {
            return Err(EvalError::Crashed("semaphore closed".into()));
        };
        let code = code.to_owned();
        let limits = self.limits.clone();
        let sandbox = self.sandbox.clone();
        // `run` blocks until the sandbox finishes, so keep it off the async
        // runtime's threads.
        tokio::task::spawn_blocking(move || sandbox.run(&code, &limits))
            .await
            .unwrap_or_else(|e| Err(EvalError::Crashed(e.to_string())))
    }

    /// Whether `/nu` works in the channel an interaction came from.
    fn allowed_in(&self, id: ChannelId, channel: Option<&PartialChannel>) -> bool {
        let thread_parent = channel
            .filter(|channel| {
                matches!(
                    channel.kind,
                    ChannelType::PublicThread
                        | ChannelType::PrivateThread
                        | ChannelType::NewsThread
                )
            })
            .map(|thread| thread.parent_id.map_or(0, |parent| parent.get()));
        let name = channel.and_then(|channel| channel.name.as_deref());
        self.channels.allow(id.get(), name, thread_parent)
    }

    /// The reply to `/nu` anywhere else. Only the person who used it sees it.
    fn wrong_channel(&self) -> CreateInteractionResponse {
        CreateInteractionResponse::Message(
            CreateInteractionResponseMessage::new()
                .content(format!(
                    "`/{COMMAND_NAME}` only works in {}.",
                    self.channels.describe()
                ))
                .ephemeral(true),
        )
    }

    async fn reply_for(&self, user: &str, input: &str) -> Vec<String> {
        let Some(code) = extract_code(input) else {
            return vec!["There was no code to run.".into()];
        };
        let result = self.run(code).await;
        if let Err(EvalError::Crashed(why)) = &result {
            eprintln!("sandbox crashed on code from {user}: {why}");
        }
        format_reply(code, &result, self.max_messages)
    }

    async fn on_command(&self, ctx: &Context, command: &CommandInteraction) {
        if !self.allowed_in(command.channel_id, command.channel.as_ref()) {
            if let Err(err) = command.create_response(ctx, self.wrong_channel()).await {
                eprintln!("error answering /{COMMAND_NAME} in another channel: {err}");
            }
            return;
        }

        let code = command
            .data
            .options
            .iter()
            .find(|option| option.name == CODE_OPTION)
            .and_then(|option| option.value.as_str());

        let Some(code) = code else {
            let modal = CreateInteractionResponse::Modal(code_modal());
            if let Err(err) = command.create_response(ctx, modal).await {
                eprintln!("error opening the code box: {err}");
            }
            return;
        };

        if let Err(err) = command.create_response(ctx, thinking()).await {
            eprintln!("error acknowledging /{COMMAND_NAME}: {err}");
            return;
        }
        let reply = self.reply_for(&command.user.name, code).await;
        send_reply(ctx, &command.token, reply).await;
    }

    async fn on_modal(&self, ctx: &Context, modal: &ModalInteraction) {
        if !self.allowed_in(modal.channel_id, modal.channel.as_ref()) {
            if let Err(err) = modal.create_response(ctx, self.wrong_channel()).await {
                eprintln!("error answering the code box in another channel: {err}");
            }
            return;
        }

        let code = modal
            .data
            .components
            .iter()
            .flat_map(|row| &row.components)
            .find_map(|component| match component {
                ActionRowComponent::InputText(input) if input.custom_id == CODE_OPTION => {
                    input.value.as_deref()
                }
                _ => None,
            })
            .unwrap_or_default();

        if let Err(err) = modal.create_response(ctx, thinking()).await {
            eprintln!("error acknowledging the code box: {err}");
            return;
        }
        let reply = self.reply_for(&modal.user.name, code).await;
        send_reply(ctx, &modal.token, reply).await;
    }
}

/// The first response to a command or code box: Discord wants one within 3
/// seconds and the code may take longer, so show "thinking..." and replace it
/// with the reply later.
///
/// (Not serenity's `defer` helpers: for a modal submission that sends a
/// deferred *update*, which only works when there's already a message to
/// update, and a code box opened from `/nu` has none.)
fn thinking() -> CreateInteractionResponse {
    CreateInteractionResponse::Defer(CreateInteractionResponseMessage::new())
}

/// Shown instead of the reply if Discord won't take it.
const REPLY_FAILED: &str = "Sorry, the reply couldn't be sent.";

/// Replace "thinking..." with the first message of the reply, then send the
/// rest as follow-ups, in order. `token` is the interaction's.
///
/// If Discord rejects the first message, try once more with a short one, so
/// the user isn't left looking at "thinking...". If it rejects a follow-up,
/// the rest aren't sent.
async fn send_reply(ctx: &Context, token: &str, reply: Vec<String>) {
    // Never ping anyone, whatever the output contains (@everyone, roles,
    // users): every message gets this.
    let no_pings = CreateAllowedMentions::new;
    let edit = |content: String| {
        EditInteractionResponse::new()
            .content(content)
            .allowed_mentions(no_pings())
            .execute(ctx, token)
    };

    let mut messages = reply.into_iter();
    let first = messages.next().unwrap_or_else(|| REPLY_FAILED.into());
    if let Err(err) = edit(first).await {
        eprintln!("error sending reply: {err}");
        if let Err(err) = edit(REPLY_FAILED.into()).await {
            eprintln!("error sending the short reply instead: {err}");
        }
        return;
    }
    for message in messages {
        let followup = CreateInteractionResponseFollowup::new()
            .content(message)
            .allowed_mentions(no_pings());
        if let Err(err) = followup.execute(ctx, (None, token)).await {
            eprintln!("error sending the rest of a reply: {err}");
            return;
        }
    }
}

#[async_trait]
impl EventHandler for Handler {
    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        match &interaction {
            Interaction::Command(command) if command.data.name == COMMAND_NAME => {
                self.on_command(&ctx, command).await
            }
            Interaction::Modal(modal) if modal.data.custom_id == MODAL_ID => {
                self.on_modal(&ctx, modal).await
            }
            _ => {}
        }
    }

    async fn ready(&self, ctx: Context, ready: Ready) {
        println!("{} is connected!", ready.user.name);
        if self.registered.swap(true, Ordering::SeqCst) {
            return;
        }
        match Command::set_global_commands(&ctx.http, vec![nu_command()]).await {
            Ok(_) => println!("Registered the /{COMMAND_NAME} command."),
            Err(err) => {
                eprintln!("error registering the /{COMMAND_NAME} command: {err}");
                self.registered.store(false, Ordering::SeqCst);
            }
        }
    }
}

/// Read a whole number from the environment, or use the default if it isn't
/// set. A value that doesn't parse stops the bot rather than being ignored.
fn env_parse<T: std::str::FromStr>(name: &str, default: T) -> T {
    match env::var(name) {
        Ok(val) => val
            .trim()
            .parse()
            .unwrap_or_else(|_| fail(&format!("{name}={val:?} is not a valid whole number."))),
        Err(_) => default,
    }
}

/// Stop the bot with an error message, before it connects to Discord.
fn fail(message: &str) -> ! {
    eprintln!("error: {message}");
    std::process::exit(1);
}

fn main() {
    // Load settings from a .env file next to where the bot is started, if any.
    dotenvy::dotenv().ok();

    let token = env::var("DISCORD_TOKEN").expect(
        "DISCORD_TOKEN is not set. Put it in a .env file or the environment (see README.md).",
    );
    // The sandbox can't see the process environment, but remove the token
    // anyway as defence in depth.
    // SAFETY: no other threads exist yet; the async runtime is started below.
    unsafe { env::remove_var("DISCORD_TOKEN") };

    const MIB: usize = 1024 * 1024;
    let defaults = Limits::default();
    let memory_mb: usize = env_parse("NU_BOT_MEMORY_MB", defaults.memory_bytes / MIB);
    let limits = Limits {
        timeout: Duration::from_millis(env_parse(
            "NU_BOT_TIMEOUT_MS",
            defaults.timeout.as_millis() as u64,
        )),
        memory_bytes: memory_mb
            .checked_mul(MIB)
            .unwrap_or_else(|| fail(&format!("NU_BOT_MEMORY_MB={memory_mb} is too large."))),
        table_width: env_parse("NU_BOT_TABLE_WIDTH", defaults.table_width),
    };

    println!("Compiling the nushell sandbox...");
    let started = std::time::Instant::now();
    let sandbox = Sandbox::new().expect("failed to compile the nushell sandbox");
    println!("Sandbox ready in {:.1?}.", started.elapsed());
    // Limits too tight for anything to run (a tiny memory cap or timeout)
    // would make every command fail. Find out now instead.
    match sandbox.run("[[ok]; [yes]]", &limits) {
        Ok(out) if out.contains("yes") => {}
        result => fail(&format!(
            "a test run failed with these settings ({result:?}). \
             Check NU_BOT_TIMEOUT_MS, NU_BOT_MEMORY_MB and NU_BOT_TABLE_WIDTH."
        )),
    }
    let max_concurrent = env_parse("NU_BOT_MAX_CONCURRENT", 4usize).max(1);
    let max_messages = env_parse("NU_BOT_MAX_MESSAGES", 5usize);
    if !(1..=MAX_MESSAGES).contains(&max_messages) {
        fail(&format!(
            "NU_BOT_MAX_MESSAGES={max_messages} must be from 1 to {MAX_MESSAGES}."
        ));
    }
    let channels = env::var("NU_BOT_CHANNELS").unwrap_or_else(|_| channels::DEFAULT.into());
    let channels = Channels::parse(&channels).unwrap_or_else(|| {
        fail("NU_BOT_CHANNELS is empty. List channel names or IDs, or use * for any channel.")
    });
    println!("/{COMMAND_NAME} works in {}.", channels.describe());

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start the async runtime");

    runtime.block_on(async move {
        let handler = Handler {
            sandbox,
            limits,
            max_messages,
            channels,
            permits: Arc::new(Semaphore::new(max_concurrent)),
            registered: AtomicBool::new(false),
        };

        // Slash commands arrive without any gateway intents, so the bot asks
        // for none (in particular not the privileged Message Content intent).
        let mut client = Client::builder(token, GatewayIntents::empty())
            .event_handler(handler)
            .await
            .expect("error creating the Discord client");

        if let Err(err) = client.start().await {
            eprintln!("the Discord client stopped with an error: {err:?}");
            std::process::exit(1);
        }
    });
}
