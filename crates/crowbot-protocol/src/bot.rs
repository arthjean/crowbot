use serde::{Deserialize, Deserializer, Serialize};

/// The longest name a bot can have, in characters.
pub const BOT_NAME_LENGTH: usize = 80;
/// The longest title a bot can have, in characters.
pub const BOT_TITLE_LENGTH: usize = 80;
/// The longest instructions a bot can have, in characters.
pub const BOT_INSTRUCTIONS_LENGTH: usize = 20_000;
/// The longest model name a bot can have, in characters.
pub const BOT_MODEL_LENGTH: usize = 200;
/// The highest tool call limit per turn a bot can have.
pub const TOOL_CALL_LIMIT_MAX: u32 = 10_000;
/// The colors an avatar is picked from, as `#rrggbb`, in the order of the hue
/// wheel, then the deep and the neutral tones. A bot created with no avatar
/// takes the next one of this list.
pub const AVATAR_COLORS: [&str; 17] = [
    "#e8483f", "#f08a24", "#f0b429", "#8ece34", "#3ecf8e", "#2fbfa0", "#38bdf8", "#3b93f0",
    "#34479c", "#5d67ee", "#8b5cf6", "#e152b0", "#f27ba5", "#a8324e", "#8b5e3c", "#d6b98c",
    "#a3a3a3",
];

/// What a bot may do without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionLevel {
    /// Every gated action waits for a person.
    AskFirst,
    /// The daemon allows each gated action once, on its own. A new bot's
    /// level.
    #[default]
    FullAccess,
}

/// The head of a bot's mascot: its outline, with or without feathers on top.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MascotShape {
    /// A round head with nothing on it.
    #[default]
    Smooth,
    /// Three feathers that stand on the head.
    Crest,
    /// Three sharp points.
    Spikes,
    /// One lock swept to the side.
    Curl,
    /// One feather that leans back.
    Plume,
    /// A head with a flat top.
    Flat,
}

impl MascotShape {
    pub const ALL: [Self; 6] = [
        Self::Smooth,
        Self::Crest,
        Self::Spikes,
        Self::Curl,
        Self::Plume,
        Self::Flat,
    ];

    /// The name of the shape in a message and in the database.
    pub fn name(self) -> &'static str {
        match self {
            Self::Smooth => "smooth",
            Self::Crest => "crest",
            Self::Spikes => "spikes",
            Self::Curl => "curl",
            Self::Plume => "plume",
            Self::Flat => "flat",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|shape| shape.name() == name)
    }
}

/// The head of the mascot at a place in a list, such as the bots in the order
/// they were made: two places next to each other get different heads.
pub fn mascot_at(place: u64) -> MascotShape {
    MascotShape::ALL[(place % MascotShape::ALL.len() as u64) as usize]
}

/// What a bot looks like: a mascot, the head of a crow seen from the front, in
/// the bot's color.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Avatar {
    /// A color as `#rrggbb`.
    pub color: String,
    #[serde(default)]
    pub shape: MascotShape,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bot {
    pub id: i64,
    pub name: String,
    pub title: String,
    pub instructions: String,
    pub avatar: Avatar,
    pub provider: String,
    /// `None` means the provider's default model.
    pub model: Option<String>,
    /// The reasoning level. `None` means the provider's default.
    #[serde(default)]
    pub effort: Option<String>,
    pub permission_level: PermissionLevel,
    /// The tool calls a turn may make. The daemon stops a turn that asks for
    /// one more. `None` sets no limit.
    #[serde(default)]
    pub tool_call_limit: Option<u32>,
    /// The folder the bot works in.
    pub workspace: String,
    pub pinned: bool,
    pub hidden: bool,
    pub created_at_ms: i64,
}

/// What a client gives to create a bot. Only the name is required: the daemon
/// chooses the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotDraft {
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub avatar: Option<Avatar>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub permission_level: Option<PermissionLevel>,
    #[serde(default)]
    pub tool_call_limit: Option<u32>,
    #[serde(default)]
    pub workspace: Option<String>,
}

/// The fields of a bot that a client changes. A field left out keeps its value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<Avatar>,
    /// `Some(None)` goes back to the provider's default model.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub model: Option<Option<String>>,
    /// `Some(None)` goes back to the provider's default reasoning level.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub effort: Option<Option<String>>,
    /// Moves the bot to another provider. Its conversations stay, and its
    /// model and reasoning level go back to the provider's defaults unless
    /// the patch sets them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_level: Option<PermissionLevel>,
    /// `Some(None)` removes the limit.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_call_limit: Option<Option<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
}

/// Reads a field that is present, so that `null` differs from a field left out.
pub(crate) fn present<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// What a bot is doing, across all its conversations. When several apply, the
/// one a person must act on first wins: waiting, then failed, then working,
/// then unread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotState {
    Idle,
    /// A turn ended since the last read mark.
    Unread,
    /// A turn is running.
    Working,
    /// The last turn of a conversation failed or was interrupted, and nobody
    /// has seen it yet.
    Failed,
    /// An approval waits for a person.
    Waiting,
}

impl BotState {
    pub fn of(waiting: bool, failed: bool, working: bool, unread: u32) -> Self {
        if waiting {
            Self::Waiting
        } else if failed {
            Self::Failed
        } else if working {
            Self::Working
        } else if unread > 0 {
            Self::Unread
        } else {
            Self::Idle
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSummary {
    pub bot: Bot,
    /// The conversation a client shows when the bot is opened.
    pub current_conversation_id: i64,
    pub state: BotState,
    /// The turns that ended since the last read mark, over all conversations.
    pub unread: u32,
    pub last_activity_ms: i64,
    #[serde(default)]
    pub preview: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_tells_a_cleared_model_from_an_untouched_one() {
        let untouched: BotPatch = serde_json::from_str("{}").unwrap();
        assert_eq!(untouched.model, None);
        let cleared: BotPatch = serde_json::from_str(r#"{"model":null}"#).unwrap();
        assert_eq!(cleared.model, Some(None));
        let chosen: BotPatch = serde_json::from_str(r#"{"model":"opus"}"#).unwrap();
        assert_eq!(chosen.model, Some(Some("opus".to_owned())));

        for patch in [untouched, cleared, chosen] {
            let wire = serde_json::to_string(&patch).unwrap();
            assert_eq!(serde_json::from_str::<BotPatch>(&wire).unwrap(), patch);
        }
    }

    #[test]
    fn a_patch_moves_a_bot_to_another_provider_and_clears_its_reasoning_level() {
        let patch: BotPatch =
            serde_json::from_str(r#"{"provider":"codex","effort":null}"#).unwrap();
        assert_eq!(patch.provider.as_deref(), Some("codex"));
        assert_eq!(patch.effort, Some(None));
        assert_eq!(patch.model, None);
        let wire = serde_json::to_string(&patch).unwrap();
        assert_eq!(wire, r#"{"effort":null,"provider":"codex"}"#);
    }

    #[test]
    fn a_bot_stored_before_reasoning_levels_has_none() {
        let bot: Bot = serde_json::from_str(
            r##"{"id":1,"name":"Atlas","title":"","instructions":"","avatar":{"color":"#3b82f6",
            "glyph":"A"},"provider":"claude","model":null,"permission_level":"ask_first",
            "workspace":"/work","pinned":false,"hidden":false,"created_at_ms":0}"##,
        )
        .unwrap();
        assert_eq!(bot.effort, None);
    }

    #[test]
    fn an_avatar_written_before_mascots_reads_with_the_first_head() {
        let avatar: Avatar = serde_json::from_str(r##"{"color":"#3b82f6","glyph":"A"}"##).unwrap();
        assert_eq!(avatar.shape, MascotShape::Smooth);
        let chosen: Avatar =
            serde_json::from_str(r##"{"color":"#3b82f6","shape":"curl"}"##).unwrap();
        assert_eq!(chosen.shape, MascotShape::Curl);
        let wire = serde_json::to_string(&chosen).unwrap();
        assert_eq!(wire, r##"{"color":"#3b82f6","shape":"curl"}"##);
    }

    #[test]
    fn a_shape_is_read_back_from_its_name() {
        for shape in MascotShape::ALL {
            assert_eq!(MascotShape::from_name(shape.name()), Some(shape));
            assert_eq!(
                serde_json::to_string(&shape).unwrap(),
                format!("\"{}\"", shape.name())
            );
        }
        assert_eq!(MascotShape::from_name("hat"), None);
        assert_eq!(MascotShape::from_name(""), None);
    }

    #[test]
    fn places_next_to_each_other_get_different_heads_and_every_head_comes_in_turn() {
        let heads: Vec<_> = (0..6).map(mascot_at).collect();
        assert_eq!(heads, MascotShape::ALL);
        for place in 0..24 {
            assert_ne!(mascot_at(place), mascot_at(place + 1));
        }
        assert_eq!(mascot_at(6), mascot_at(0));
    }

    #[test]
    fn a_draft_needs_only_a_name_and_a_new_bot_has_full_access() {
        let draft: BotDraft = serde_json::from_str(r#"{"name":"Atlas"}"#).unwrap();
        assert_eq!(draft.name, "Atlas");
        assert_eq!(draft.permission_level, None);
        assert_eq!(PermissionLevel::default(), PermissionLevel::FullAccess);
    }

    #[test]
    fn the_state_a_person_must_act_on_first_wins() {
        assert_eq!(BotState::of(true, true, true, 3), BotState::Waiting);
        assert_eq!(BotState::of(false, true, true, 3), BotState::Failed);
        assert_eq!(BotState::of(false, false, true, 3), BotState::Working);
        assert_eq!(BotState::of(false, false, false, 3), BotState::Unread);
        assert_eq!(BotState::of(false, false, false, 0), BotState::Idle);
    }
}
