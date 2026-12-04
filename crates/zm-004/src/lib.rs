//! ZM-R004: Rust port of the Zero home landing screen.
//!
//! The single source file for this lane,
//! `apps/mail/components/home/HomeContent.tsx`, is a marketing page. Its React
//! behavior is reduced to the plain data it renders, the screen state, and the
//! commands its controls emit. See [`screen`] for the port.

mod screen;

pub use screen::{
    compose_preview, feature_cards, first_row_prompts, hero_section, second_row_prompts, tabs,
    FeatureCard, HeroSection, HomeCommand, HomeState, Route, Session, SignInProvider, Tab, Theme,
    DEFAULT_TAB, SIGN_IN_ERROR,
};

#[cfg(test)]
mod tests {
    use super::*;
    use mail_core::Draft;

    #[test]
    fn get_started_signed_in_navigates_to_inbox_rather_than_signing_in() {
        let state = HomeState::new(Some(Session {
            account_email: "me@example.com".into(),
        }));
        assert_eq!(
            state.get_started("https://zero.example"),
            HomeCommand::Navigate(Route::Inbox)
        );
    }

    #[test]
    fn get_started_anonymous_asks_host_for_google_sign_in_at_origin_mail() {
        let state = HomeState::new(None);
        match state.get_started("https://zero.example") {
            HomeCommand::SignIn {
                provider,
                callback_url,
            } => {
                assert_eq!(provider, SignInProvider::Google);
                assert_eq!(callback_url, "https://zero.example/mail");
            }
            other => panic!("expected a sign-in command, got {other:?}"),
        }
    }

    #[test]
    fn landing_screen_locks_dark_theme_and_the_default_tab_on_mount() {
        let mut state = HomeState::new(None);
        state.apply_mount_effect();
        assert_eq!(state.theme, Theme::Dark);
        assert_eq!(state.selected_tab, DEFAULT_TAB);
        assert_eq!(DEFAULT_TAB, "smart-categorization");
        // An unknown tab value is rejected and leaves the selection intact.
        assert!(!state.select_tab("no-such-tab"));
        assert_eq!(state.selected_tab, DEFAULT_TAB);
    }

    #[test]
    fn prompts_and_compose_preview_are_render_data_never_executable_queries() {
        // The chip labels are natural-language examples; none is a search
        // operator, and the port keeps them as inert display strings.
        for prompt in first_row_prompts().into_iter().chain(second_row_prompts()) {
            for operator in ["from:", "to:", "subject:", "is:", "has:", "in:", "label:"] {
                assert!(
                    !prompt.to_lowercase().contains(operator),
                    "prompt chip must not carry a search operator: {prompt}"
                );
            }
        }

        // The compose mockup is a plain `Draft` fixture and is not sent.
        let preview: Draft = compose_preview();
        assert_eq!(preview.subject, "Re: Code review feedback");
        assert_eq!(preview.to, vec!["Adam".to_string(), "Ryan".to_string()]);
        assert!(!preview.plain.is_empty());

        // Static content the page renders is present and non-empty.
        assert_eq!(tabs().len(), 3);
        assert_eq!(feature_cards().len(), 3);
        assert_eq!(hero_section().fine_print, "No credit card required.");
    }
}
