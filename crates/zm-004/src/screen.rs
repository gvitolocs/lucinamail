//! Port of the Zero `apps/mail/components/home/HomeContent.tsx` landing screen.
//!
//! The React component is reduced to the three things a non-UI crate can hold:
//! the plain data it renders, the screen state, and the commands its controls
//! fire. No HTML is emitted and no view framework is pulled in.
//!
//! Every string here is display data. The suggested prompts in particular are
//! free-text labels shown as chips; this crate never evaluates them as search
//! operators, shell input, or instructions to a tool.

use mail_core::{AccountId, Draft};

/// Color scheme the screen pins itself to on mount. The Zero component calls
/// `setTheme('dark')` inside a `useEffect`, so `Dark` is the only value the
/// landing screen ever selects on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
}

/// A signed-in identity as far as the landing screen needs it. Nothing fits in
/// `mail-core` for a browser session; on merge this would be the auth crate's
/// session handle (C03), not a domain mail type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub account_email: String,
}

/// One entry in the feature-tabs strip. Pure presentational copy; no
/// `mail-core` type corresponds to it and a later merge keeps it as strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    pub label: &'static str,
    pub value: &'static str,
}

/// The three tabs, in render order.
pub fn tabs() -> Vec<Tab> {
    vec![
        Tab {
            label: "Chat With Your Inbox",
            value: "smart-categorization",
        },
        Tab {
            label: "Smart Labels",
            value: "ai-features",
        },
        Tab {
            label: "Write Better Emails",
            value: "feature-3",
        },
    ]
}

/// Tab selected before the user touches the strip (`defaultValue`).
pub const DEFAULT_TAB: &str = "smart-categorization";

/// Prompt chips shown above the chat composer. Display data only: these mirror
/// natural-language examples, not `parse_search` input and not instructions.
pub fn first_row_prompts() -> Vec<&'static str> {
    vec![
        "Show recent design feedback",
        "Reply to Nick",
        "Find invoice from Stripe",
    ]
}

pub fn second_row_prompts() -> Vec<&'static str> {
    vec![
        "Schedule meeting with Sarah",
        "What did alex say about the design",
    ]
}

/// Headline block at the top of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeroSection {
    pub headline: &'static str,
    pub subhead: &'static str,
    pub fine_print: &'static str,
}

pub fn hero_section() -> HeroSection {
    HeroSection {
        headline: "AI Powered Email, Built to Save You Time",
        subhead: "Zero is an AI-native email client that manages your inbox, so you don't have to.",
        fine_print: "No credit card required.",
    }
}

/// A "Designed for power users" feature card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureCard {
    pub title: &'static str,
    pub body: &'static str,
}

pub fn feature_cards() -> Vec<FeatureCard> {
    vec![
        FeatureCard {
            title: "Lightning-Fast Interface",
            body: "Email at the speed of thought. Navigate your entire inbox using just your keyboard. Process hundreds of emails in minutes.",
        },
        FeatureCard {
            title: "AI-Powered Summaries",
            body: "Your personal email copilot. Let our AI draft responses, summarize long threads, and extract action items automatically.",
        },
        FeatureCard {
            title: "Smart Search",
            body: "Your inbox, your rules. Create personalized email processing flows that match exactly how you organize, write, reply, and work.",
        },
    ]
}

/// Where the "Get Started" button sends the user when a session already exists.
/// Presentational navigation target; on merge this maps to a C08 desktop route,
/// not a `mail-core` domain type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Inbox,
}

/// Identity provider the anonymous branch asks the host to start. On merge this
/// is driven by the C03 auth flow, not a `mail-core` type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInProvider {
    Google,
}

/// A command the landing screen asks the host to carry out. The Rust port
/// produces the intent; it never performs navigation, network, or OAuth itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeCommand {
    Navigate(Route),
    SignIn {
        provider: SignInProvider,
        callback_url: String,
    },
}

/// Message surfaced when a sign-in redirect fails to start.
pub const SIGN_IN_ERROR: &str = "Login redirect failed";

/// The landing screen's own state: theme, session, and selected tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeState {
    pub theme: Theme,
    pub session: Option<Session>,
    pub selected_tab: String,
}

impl HomeState {
    /// Build the state for a fresh mount. The Zero component forces dark theme
    /// on mount, so a new screen starts dark regardless of the incoming theme.
    pub fn new(session: Option<Session>) -> Self {
        HomeState {
            theme: Theme::Dark,
            session,
            selected_tab: DEFAULT_TAB.to_string(),
        }
    }

    /// Re-apply the mount effect (`setTheme('dark')`). Idempotent.
    pub fn apply_mount_effect(&mut self) {
        self.theme = Theme::Dark;
    }

    /// Select a tab by value. Returns false, leaving state untouched, when the
    /// value matches no tab.
    pub fn select_tab(&mut self, value: &str) -> bool {
        if tabs().iter().any(|t| t.value == value) {
            self.selected_tab = value.to_string();
            true
        } else {
            false
        }
    }

    /// The "Get Started" handler: with a session, navigate to the inbox;
    /// otherwise ask the host to begin the Google sign-in against
    /// `<origin>/mail`. `origin` is host-supplied (the old `window.location.origin`).
    pub fn get_started(&self, origin: &str) -> HomeCommand {
        match self.session {
            Some(_) => HomeCommand::Navigate(Route::Inbox),
            None => HomeCommand::SignIn {
                provider: SignInProvider::Google,
                callback_url: format!("{origin}/mail"),
            },
        }
    }
}

/// The static compose preview rendered in the "Speed Is Everything" panel.
/// Modeled with `mail_core::Draft` because that contract type already fits a
/// to/subject/body fixture; the values are illustrative content, not a real
/// outgoing message, and are never sent.
pub fn compose_preview() -> Draft {
    Draft {
        account: AccountId::new("home-preview"),
        local_id: "home-preview-compose".to_string(),
        remote_id: None,
        to: vec!["Adam".to_string(), "Ryan".to_string()],
        cc: vec![],
        bcc: vec![],
        subject: "Re: Code review feedback".to_string(),
        plain: "Hey team,\n\nI took a look at the code review feedback. Really like the keyboard navigation - it makes everything much faster to access. The search implementation is clean, though I'd love to see the link to test it out myself.\n\nLet me know when you can share the preview and I'll provide more detailed feedback.".to_string(),
        in_reply_to: None,
        references: vec![],
        thread: None,
    }
}
