use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use base64::{Engine as _, engine::general_purpose};

type Error = Box<dyn std::error::Error + Send + Sync>;
type Context<'a> = poise::Context<'a, Data, Error>;

struct Data {}

#[derive(Serialize, Deserialize, Debug)]
struct ServerConfig {
    server_name: String,
    roles: Vec<RoleConfig>,
    categories: Vec<String>,
    channels: Vec<ChannelConfig>,
    server_icon_prompt: String,
    server_banner_prompt: String,
    custom_emojis: Vec<EmojiConfig>,
}

#[derive(Serialize, Deserialize, Debug)]
struct RoleConfig {
    name: String,
    position: u16, // Fixed: Serenity expects u16 for role position
    permissions: Vec<String>,
    color: Option<String>,
}

#[derive(Serialize, Deserialize, Debug)]
struct ChannelConfig {
    name: String,
    category: String,
    #[serde(rename = "type")]
    channel_type: String,
}

#[derive(Serialize, Deserialize, Debug)]
struct EmojiConfig {
    name: String,
    prompt: String,
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    let token = std::env::var("TOK").expect("Missing TOK");
    let intents = serenity::GatewayIntents::non_privileged()
        | serenity::GatewayIntents::GUILD_MESSAGES
        | serenity::GatewayIntents::MESSAGE_CONTENT;

    let options = poise::FrameworkOptions {
        commands: vec![create_server(), list()],
        prefix_options: poise::PrefixFrameworkOptions {
            prefix: Some("!".to_string()),
            additional_prefixes: vec![
                poise::Prefix::Literal("/"),
            ],
            ..Default::default()
        },
        ..Default::default()
    };

    let framework = poise::Framework::builder()
        .options(options)
        .setup(|ctx, _ready, framework| {
            Box::pin(async move {
                poise::builtins::register_globally(ctx, &framework.options().commands).await?;
                Ok(Data {})
            })
        })
        .build();

    let mut client = serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .await
        .unwrap();

    let port = std::env::var("PORT").unwrap_or_else(|_| "8080".to_string());
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{}", port))
        .await
        .expect("Failed to bind to port");
    
    let app = axum::Router::new()
        .route("/", axum::routing::get(|| async { "Bot is alive!" }));

    println!("Listening on port {}", port);

    tokio::join!(
        async {
            if let Err(e) = client.start().await {
                eprintln!("Client error: {:?}", e);
            }
        },
        async {
            let _ = axum::serve(listener, app).await;
        }
    );
}

#[poise::command(
    prefix_command,
    slash_command,
    aliases("ls", "help", "commands", "?")
)]
async fn list(ctx: Context<'_>) -> Result<(), Error> {
    let mut command_names: Vec<String> = Vec::new();
    for cmd in &ctx.framework().options().commands {
        if cmd.name != "list" {
            command_names.push(format!("!{}", cmd.name));
        }
    }
    let response = format!("Available commands:\n{}", command_names.join("\n"));
    ctx.say(response).await?;
    Ok(())
}

#[poise::command(
    prefix_command,
    slash_command,
    description_localized("en-US", "Generates and configures a complete Discord server structure based on a specified theme using AI")
)]
async fn create_server(ctx: Context<'_>, theme: String) -> Result<(), Error> {
    ctx.defer().await?;

    let guild_id = ctx.guild_id().ok_or("Must be used in a server")?;
    let guild = guild_id.to_partial_guild(ctx).await?;

    let is_community = guild.features.iter().any(|f| f == "COMMUNITY");
    let server_type = if is_community {
        "Community Server (NO voice channels allowed)"
    } else {
        "Regular Server"
    };

    let config = generate_server_config(&theme, server_type, is_community).await?;

    // 1. Set server name
    if let Err(e) = guild_id.edit(ctx, serenity::builder::EditGuild::new().name(&config.server_name)).await {
        eprintln!("Failed to edit guild name: {:?}", e);
    }
    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    // 2. Set server icon
    if let Ok(icon_bytes) = generate_image(&config.server_icon_prompt).await {
        let icon = serenity::builder::CreateAttachment::bytes(icon_bytes, "icon.png");
        if let Err(e) = guild_id.edit(ctx, serenity::builder::EditGuild::new().icon(Some(&icon))).await {
            eprintln!("Failed to edit guild icon: {:?}", e);
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
    }

    // 3. Set server banner (if not community and server has required boost level)
    if !is_community {
        if let Ok(banner_bytes) = generate_image(&config.server_banner_prompt).await {
            let banner_base64 = format!("data:image/png;base64,{}", general_purpose::STANDARD.encode(&banner_bytes));
            if let Err(e) = guild_id.edit(ctx, serenity::builder::EditGuild::new().banner(Some(banner_base64))).await {
                eprintln!("Failed to edit guild banner (may require Server Boost Level 2): {:?}", e);
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        }
    }

    // Determine bot's highest role position to prevent 403 Forbidden on role hierarchy and permissions
    let current_user = ctx.serenity_context().http.get_current_user().await?;
    let bot_member = guild_id.member(ctx, current_user.id).await.ok();
    let guild_roles = guild_id.roles(ctx).await.unwrap_or_default();
    let max_bot_pos = bot_member
        .as_ref()
        .map(|m| {
            m.roles
                .iter()
                .filter_map(|r| guild_roles.get(r).map(|role| role.position))
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0);

    let bot_permissions = bot_member
        .as_ref()
        .map(|m| {
            let mut perms = serenity::model::Permissions::empty();
            if let Some(everyone_role) = guild_roles.get(&serenity::model::id::RoleId::new(guild_id.get())) {
                perms |= everyone_role.permissions;
            }
            for r in &m.roles {
                if let Some(role) = guild_roles.get(r) {
                    perms |= role.permissions;
                }
            }
            perms
        })
        .unwrap_or_else(serenity::model::Permissions::all);

    // 4. Create roles
    for role_config in &config.roles {
        let mut permissions = serenity::model::Permissions::empty();
        for perm in &role_config.permissions {
            permissions |= parse_permission(perm);
        }

        // Discord forbids granting permissions or setting a position equal to or higher than the bot's own
        if !bot_permissions.contains(serenity::model::Permissions::ADMINISTRATOR) {
            permissions &= bot_permissions;
        }

        let mut role_builder = serenity::builder::EditRole::new()
            .name(&role_config.name)
            .permissions(permissions);

        // Only set position if it is below the bot's highest role position
        if max_bot_pos > 1 {
            let clamped_pos = role_config.position.min(max_bot_pos.saturating_sub(1));
            if clamped_pos > 0 {
                role_builder = role_builder.position(clamped_pos);
            }
        }

        if let Some(color_str) = &role_config.color {
            if let Ok(color) = u32::from_str_radix(color_str.trim_start_matches('#'), 16) {
                role_builder = role_builder.colour(color);
            }
        }

        if let Err(e) = guild_id.create_role(ctx, role_builder).await {
            eprintln!("Failed to create role '{}': {:?}", role_config.name, e);
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
    }

    // 5. Create categories
    let mut category_ids = std::collections::HashMap::new();
    for cat_name in &config.categories {
        match guild_id.create_channel(
            ctx, 
            serenity::builder::CreateChannel::new(cat_name).kind(serenity::model::channel::ChannelType::Category)
        ).await {
            Ok(channel) => {
                category_ids.insert(cat_name.clone(), channel.id);
            }
            Err(e) => {
                eprintln!("Failed to create category '{}': {:?}", cat_name, e);
            }
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
    }

    // 6. Create channels
    for channel_config in &config.channels {
        if is_community && channel_config.channel_type == "voice" {
            continue;
        }

        let category_id = category_ids.get(&channel_config.category).copied();
        let channel_type = if channel_config.channel_type == "voice" {
            serenity::model::channel::ChannelType::Voice
        } else {
            serenity::model::channel::ChannelType::Text
        };

        // Conditionally apply category to avoid Option<ChannelId> type mismatch
        let mut channel_builder = serenity::builder::CreateChannel::new(&channel_config.name)
            .kind(channel_type);
            
        if let Some(cat_id) = category_id {
            channel_builder = channel_builder.category(cat_id);
        }

        if let Err(e) = guild_id.create_channel(ctx, channel_builder).await {
            eprintln!("Failed to create channel '{}': {:?}", channel_config.name, e);
        }
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
    }

    // 7. Create custom emojis
    for emoji_config in &config.custom_emojis {
        if let Ok(emoji_bytes) = generate_image(&config.emoji_prompt(emoji_config)).await {
            let emoji_data = format!("data:image/png;base64,{}", general_purpose::STANDARD.encode(&emoji_bytes));
            let _ = guild_id.create_emoji(ctx.http(), &emoji_config.name, &emoji_data).await;
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        }
    }

    let server_type_msg = if is_community { "Community" } else { "Regular" };
    ctx.say(format!("Created server '{}' ({}) with {} emojis!", config.server_name, server_type_msg, config.custom_emojis.len())).await?;
    
    Ok(())
}

trait EmojiConfigExt {
    fn emoji_prompt(&self, emoji: &EmojiConfig) -> String;
}

impl EmojiConfigExt for ServerConfig {
    fn emoji_prompt(&self, emoji: &EmojiConfig) -> String {
        emoji.prompt.clone()
    }
}

async fn generate_server_config(theme: &str, server_type: &str, is_community: bool) -> Result<ServerConfig, Error> {
    let api_key = std::env::var("AI").expect("Missing AI");
    let client = reqwest::Client::new();

    let channel_rules = if is_community {
        "NO voice channels allowed. Only text/announcement/forum channels."
    } else {
        "Can have both text and voice channels."
    };

    let json_template = "{\n  \"server_name\": \"Clean Server Name\",\n  \"roles\": [\n    {\"name\": \"Admin\", \"position\": 10, \"permissions\": [\"ADMINISTRATOR\"], \"color\": \"#FF0000\"},\n    {\"name\": \"Member\", \"position\": 1, \"permissions\": [\"VIEW_CHANNEL\", \"SEND_MESSAGES\"], \"color\": \"#00FF00\"}\n  ],\n  \"categories\": [\"Welcome\", \"General\"],\n  \"channels\": [\n    {\"name\": \"general\", \"category\": \"General\", \"type\": \"text\"}\n  ],\n  \"server_icon_prompt\": \"Clean modern vector icon representing the theme\",\n  \"server_banner_prompt\": \"Cinematic landscape wallpaper representing the theme\",\n  \"custom_emojis\": [\n    {\"name\": \"star\", \"prompt\": \"A vibrant golden star emoji with transparent background\"}\n  ]\n}";

    let system_prompt = format!(
        "You are an expert Discord server architect and designer. Given a theme, create a coherent, tasteful, and polished server layout.\n\
        Server Type: {}\n\
        {}\n\n\
        DESIGN AND NAMING GUIDELINES:\n\
        - Keep names clean, concise, and professional. Avoid redundant, repetitive, doubled, or tripled compound words (e.g., use 'announcements', NOT 'server-news-announcements-updates'; use 'general', NOT 'general-chat-lounge-discussion').\n\
        - Channel names must use clean lower-kebab-case (e.g., 'rules', 'resources', 'general', 'bot-commands').\n\
        - Categories should be clear and distinct (e.g., 'Information', 'Text Channels', 'Voice Lounges').\n\
        - Roles should form an orderly hierarchy without clutter or excessive duplicate roles.\n\
        - Emoji names must be concise alphanumeric snake_case (e.g., 'fire_heart', 'cool_gem').\n\n\
        Return ONLY valid JSON matching this schema (no markdown formatting, no code block backticks):\n\
        {}\n\n\
        For roles: position (higher = higher in hierarchy, max 255), permissions (ADMINISTRATOR, MANAGE_GUILD, KICK_MEMBERS, BAN_MEMBERS, MANAGE_CHANNELS, MANAGE_MESSAGES, VIEW_CHANNEL, SEND_MESSAGES, etc.), color (hex code).\n\
        Create 5-8 roles, 3-5 categories, 8-15 channels, 5-10 emojis. Ensure prompts for icon, banner, and emojis describe high-aesthetic, professional graphics.",
        server_type, channel_rules, json_template
    );

    let mut last_err: Option<Error> = None;
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(tokio::time::Duration::from_millis(2000 * attempt)).await;
        }

        let res = client
            .post(format!("https://generativelanguage.googleapis.com/v1beta/models/gemini-flash-latest:generateContent?key={}", api_key))
            .json(&serde_json::json!({
                "contents": [{"parts": [{"text": format!("Theme: {}", theme)}]}],
                "systemInstruction": {"parts": [{"text": system_prompt}]},
                "generationConfig": {
                    "temperature": 0.4,
                    "responseMimeType": "application/json"
                }
            }))
            .send()
            .await;

        let response = match res {
            Ok(r) => match r.json::<serde_json::Value>().await {
                Ok(json) => json,
                Err(e) => {
                    last_err = Some(e.into());
                    continue;
                }
            },
            Err(e) => {
                last_err = Some(e.into());
                continue;
            }
        };

        if let Some(err) = response.get("error") {
            last_err = Some(format!("API error: {:?}", err).into());
            continue;
        }

        let content = match response.pointer("/candidates/0/content/parts/0/text").and_then(|v| v.as_str()) {
            Some(c) => c,
            None => {
                last_err = Some("Invalid AI response: missing text field".into());
                continue;
            }
        };

        let json_str = if let Some(start) = content.find("```json") {
            let after = &content[start + 7..];
            match after.find("```") {
                Some(end) => after[..end].trim(),
                None => after.trim(),
            }
        } else if let Some(start) = content.find("```") {
            let after = &content[start + 3..];
            match after.find("```") {
                Some(end) => after[..end].trim(),
                None => after.trim(),
            }
        } else {
            content.trim()
        };

        match serde_json::from_str::<ServerConfig>(json_str) {
            Ok(config) => return Ok(config),
            Err(e) => {
                last_err = Some(e.into());
                continue;
            }
        }
    }

    Err(last_err.unwrap_or_else(|| "Failed to generate server config after retries".into()))
}

async fn generate_image(prompt: &str) -> Result<Vec<u8>, Error> {
    let api_key = std::env::var("AI").expect("Missing AI");
    let client = reqwest::Client::new();

    let mut last_err: Option<Error> = None;
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(tokio::time::Duration::from_millis(2000 * attempt)).await;
        }

        let res = client
            .post(format!("https://generativelanguage.googleapis.com/v1beta/models/imagen-3.0-generate-002:predict?key={}", api_key))
            .json(&serde_json::json!({
                "instances": [{"prompt": prompt}],
                "parameters": {
                    "sampleCount": 1,
                    "aspectRatio": "1:1"
                }
            }))
            .send()
            .await;

        let response = match res {
            Ok(r) => match r.json::<serde_json::Value>().await {
                Ok(json) => json,
                Err(e) => {
                    last_err = Some(e.into());
                    continue;
                }
            },
            Err(e) => {
                last_err = Some(e.into());
                continue;
            }
        };

        if let Some(predictions) = response.get("predictions").and_then(|p| p.as_array()) {
            if let Some(first) = predictions.first() {
                if let Some(b64) = first.get("bytesBase64Encoded").and_then(|b| b.as_str()) {
                    return Ok(general_purpose::STANDARD.decode(b64)?);
                }
            }
        }

        if let Some(parts) = response.pointer("/candidates/0/content/parts").and_then(|p| p.as_array()) {
            for part in parts {
                if let Some(inline_data) = part.get("inlineData") {
                    if let Some(b64) = inline_data.get("data").and_then(|d| d.as_str()) {
                        return Ok(general_purpose::STANDARD.decode(b64)?);
                    }
                }
            }
        }

        if let Some(err) = response.get("error") {
            last_err = Some(format!("Image API error: {:?}", err).into());
        } else {
            last_err = Some("No image data in response".into());
        }
    }

    Err(last_err.unwrap_or_else(|| "Failed to generate image after retries".into()))
}

fn parse_permission(perm: &str) -> serenity::model::Permissions {
    match perm.to_uppercase().as_str() {
        "ADMINISTRATOR" => serenity::model::Permissions::ADMINISTRATOR,
        "MANAGE_GUILD" => serenity::model::Permissions::MANAGE_GUILD,
        "MANAGE_CHANNELS" => serenity::model::Permissions::MANAGE_CHANNELS,
        "MANAGE_MESSAGES" => serenity::model::Permissions::MANAGE_MESSAGES,
        "MANAGE_ROLES" => serenity::model::Permissions::MANAGE_ROLES,
        "KICK_MEMBERS" => serenity::model::Permissions::KICK_MEMBERS,
        "BAN_MEMBERS" => serenity::model::Permissions::BAN_MEMBERS,
        "VIEW_CHANNEL" => serenity::model::Permissions::VIEW_CHANNEL,
        "SEND_MESSAGES" => serenity::model::Permissions::SEND_MESSAGES,
        "EMBED_LINKS" => serenity::model::Permissions::EMBED_LINKS,
        "ATTACH_FILES" => serenity::model::Permissions::ATTACH_FILES,
        "READ_MESSAGE_HISTORY" => serenity::model::Permissions::READ_MESSAGE_HISTORY,
        "MENTION_EVERYONE" => serenity::model::Permissions::MENTION_EVERYONE,
        "USE_EXTERNAL_EMOJIS" => serenity::model::Permissions::USE_EXTERNAL_EMOJIS,
        "CONNECT" => serenity::model::Permissions::CONNECT,
        "SPEAK" => serenity::model::Permissions::SPEAK,
        "MUTE_MEMBERS" => serenity::model::Permissions::MUTE_MEMBERS,
        "DEAFEN_MEMBERS" => serenity::model::Permissions::DEAFEN_MEMBERS,
        "MOVE_MEMBERS" => serenity::model::Permissions::MOVE_MEMBERS,
        _ => serenity::model::Permissions::empty(),
    }
}
