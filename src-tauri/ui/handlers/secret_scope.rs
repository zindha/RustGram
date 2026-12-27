#[derive(Clone, PartialEq, Eq)]
pub(super) struct Scope {
    pub account: String,
    pub id: i64,
    pub epoch: u64,
}

impl Scope {
    pub fn new(account: &str, id: i64, epoch: u64) -> Self {
        Self {
            account: account.to_owned(),
            id,
            epoch,
        }
    }

    pub fn clear_draft(&self, active: &Self, success: bool) -> bool {
        success && self == active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_send_retains_private_draft() {
        let scope = Scope::new("one", 5, 1);
        assert!(!scope.clear_draft(&scope, false));
        assert!(scope.clear_draft(&scope, true));
    }

    #[test]
    fn late_result_cannot_clear_another_draft() {
        let sent = Scope::new("one", 5, 1);
        for active in [
            Scope::new("two", 5, 1),
            Scope::new("one", 6, 1),
            Scope::new("one", 5, 2),
        ] {
            assert!(!sent.clear_draft(&active, true));
        }
    }

    #[test]
    fn deletion_confirmation_tracks_identity_across_refresh() {
        let panel = include_str!("../app.slint")
            .split_once("secret-panel :=")
            .unwrap()
            .1;
        assert!(panel.contains("root.secret-removal = line.message-id"));
        assert!(panel.contains("root.secret-removal == line.message-id"));
        assert!(panel.contains("root.secret-action(\"delete\", 0)"));
        assert!(panel.contains("root.secret-action(\"clear\", 0)"));
    }

    #[test]
    fn private_panel_has_no_cloud_composer_bindings() {
        let source = include_str!("../app.slint");
        let panel = source
            .split_once("secret-panel :=")
            .expect("secret panel")
            .1
            .split_once("if root.app-locked")
            .unwrap()
            .0;
        assert!(panel.contains("root.secret-draft"));
        for binding in ["root.draft", "root.send-message", "root.paste-clipboard"] {
            assert!(!panel.contains(binding));
        }
    }
}
