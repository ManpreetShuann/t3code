//! The two empty workspaces: no projects yet (`NoProjectsHero.tsx`) and no
//! thread open (`NoActiveThreadState.tsx`).

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Hero {
    pub(crate) title: &'static str,
    pub(crate) description: &'static str,
}

pub(crate) fn hero(thread_open: bool, has_project: bool) -> Option<Hero> {
    if thread_open {
        return None;
    }
    Some(if has_project {
        Hero {
            title: "Pick a thread to continue",
            description: "Select an existing thread or create a new one to get started.",
        }
    } else {
        Hero {
            title: "What should we work on?",
            description: "Add a project to start your first thread.",
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_matches_the_original_screens() {
        assert_eq!(hero(true, true), None);
        assert_eq!(hero(false, true).unwrap().title, "Pick a thread to continue");
        assert_eq!(
            hero(false, true).unwrap().description,
            "Select an existing thread or create a new one to get started."
        );
        assert_eq!(hero(false, false).unwrap().title, "What should we work on?");
        assert_eq!(hero(false, false).unwrap().description, "Add a project to start your first thread.");
    }
}
