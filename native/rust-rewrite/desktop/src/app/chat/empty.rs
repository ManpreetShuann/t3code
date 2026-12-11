//! Empty states for the live desktop transcript.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Hero {
    pub(crate) title: &'static str,
    pub(crate) description: &'static str,
}

pub(crate) fn hero(has_project: bool, has_threads: bool) -> Hero {
    if has_project && !has_threads {
        Hero {
            title: "What should we work on?",
            description: "Send a message below to start your first thread.",
        }
    } else if has_project {
        Hero {
            title: "Pick a thread to continue",
            description: "Select an existing thread or create a new one to get started.",
        }
    } else {
        Hero {
            title: "What should we work on?",
            description: "Add a project to start your first thread.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_matches_the_original_screens() {
        assert_eq!(
            hero(true, false).description,
            "Send a message below to start your first thread."
        );
        assert_eq!(hero(true, true).title, "Pick a thread to continue");
        assert_eq!(
            hero(true, true).description,
            "Select an existing thread or create a new one to get started."
        );
        assert_eq!(hero(false, false).title, "What should we work on?");
        assert_eq!(
            hero(false, false).description,
            "Add a project to start your first thread."
        );
    }
}
