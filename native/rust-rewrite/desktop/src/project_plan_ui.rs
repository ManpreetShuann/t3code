//! Inert task summary attached to one generated Preview attempt.

use std::ops::Range;

use gpui::{Context, Div, Window, div, prelude::*, px, rgb, rgba};

use crate::{
    appearance::Palette,
    project_chat_data::{PlanStep, PlanStepStatus, RunPlan},
};

use super::{ProjectView, control};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Completion {
    done: usize,
    total: usize,
}

impl Completion {
    fn for_steps(steps: &[PlanStep]) -> Self {
        Self {
            done: steps
                .iter()
                .filter(|step| step.status == PlanStepStatus::Completed)
                .count(),
            total: steps.len(),
        }
    }

    fn all_done(self) -> bool {
        self.total > 0 && self.done == self.total
    }

    fn label(self) -> String {
        format!("{}/{}", self.done, self.total)
    }
}

fn step_marker(status: PlanStepStatus) -> (&'static str, &'static str) {
    match status {
        PlanStepStatus::Pending => ("○", "Pending"),
        PlanStepStatus::Running => ("⊙", "Running"),
        PlanStepStatus::Completed => ("✓", "Completed"),
    }
}

#[derive(Default)]
pub(super) struct State {
    plan: Option<RunPlan>,
    expanded: bool,
    // Invalidating permanently suppresses delayed snapshots for this attempt.
    closed: bool,
}

impl State {
    pub(super) fn observe(&mut self, plan: Option<&RunPlan>) {
        if !self.closed
            && let Some(plan) = plan
            && self
                .plan
                .as_ref()
                .is_none_or(|latest| plan.revision > latest.revision)
        {
            self.plan = Some(plan.clone());
        }
    }

    pub(super) fn close(&mut self) {
        self.plan = None;
        self.expanded = false;
        self.closed = true;
    }

    pub(super) fn toggle(&mut self) {
        if !self.closed && self.plan.is_some() {
            self.expanded = !self.expanded;
        }
    }

    fn visible_steps(&self) -> &[PlanStep] {
        self.plan
            .as_ref()
            .map_or(&[], |plan| &plan.steps[self.visible_range()])
    }

    fn visible_range(&self) -> Range<usize> {
        let Some(plan) = &self.plan else { return 0..0 };
        if self.expanded {
            return 0..plan.steps.len();
        }
        let current = plan
            .steps
            .iter()
            .position(|step| step.status == PlanStepStatus::Running)
            .or_else(|| {
                plan.steps
                    .iter()
                    .position(|step| step.status == PlanStepStatus::Pending)
            });
        current.map_or(0..0, |index| index..index + 1)
    }

    pub(super) fn render(
        &self,
        palette: Palette,
        view: &ProjectView,
        window: &Window,
        cx: &mut Context<ProjectView>,
    ) -> Option<Div> {
        let plan = self.plan.as_ref()?;
        let steps = self.visible_steps();
        let completion = Completion::for_steps(&plan.steps);
        let label = if self.expanded {
            "⌄ Collapse tasks"
        } else {
            "› Expand tasks"
        };
        let toggle = control(
            palette,
            "project-chat-plan-toggle",
            label.into(),
            &view.chat_plan_focus,
            window,
            cx,
            |view, _, cx| {
                view.chat.plan.toggle();
                cx.notify();
            },
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(rgba(palette.border_rgba))
                .bg(rgb(palette.composer_surface))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(div().text_sm().child("Tasks"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(if completion.all_done() {
                                            palette.positive
                                        } else {
                                            palette.muted
                                        }))
                                        .child(completion.label()),
                                )
                                .child(toggle),
                        ),
                )
                .child(
                    div()
                        .id("project-chat-plan-steps")
                        .overflow_y_scroll()
                        .max_h(px(192.))
                        .children(steps.is_empty().then(|| {
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child("All done")
                        }))
                        .children(self.visible_range().zip(steps).map(|(position, step)| {
                            let (marker, label) = step_marker(step.status);
                            let (marker_color, text_color) = match step.status {
                                PlanStepStatus::Pending => (palette.muted, palette.muted),
                                PlanStepStatus::Running => (palette.action, palette.foreground),
                                PlanStepStatus::Completed => (palette.positive, palette.muted),
                            };
                            div()
                                // Fixture steps have no durable provider ID.
                                .id(("project-chat-plan-step", position))
                                .flex()
                                .items_start()
                                .gap_2()
                                .py_1()
                                .min_w_0()
                                .text_xs()
                                .child(
                                    div()
                                        .w(px(10.))
                                        .flex_shrink_0()
                                        .text_color(rgb(marker_color))
                                        .child(marker),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(rgb(text_color))
                                        .child(step.text.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(rgb(palette.muted))
                                        .child(label),
                                )
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PlanStepStatus::{Completed, Pending, Running};

    #[test]
    fn step_positions_survive_collapse_and_revision() {
        use PlanStepStatus::{Completed, Pending, Running};
        let mut state = State::default();
        state.observe(Some(&plan(1, &[Completed, Running, Pending])));
        assert_eq!(state.visible_range(), 1..2);
        state.toggle();
        assert_eq!(state.visible_range(), 0..3);
        state.observe(Some(&plan(2, &[Completed, Completed, Running])));
        assert_eq!(state.visible_range(), 0..3);
        state.toggle();
        assert_eq!(state.visible_range(), 2..3);
    }

    fn plan(revision: u64, stages: &[PlanStepStatus]) -> RunPlan {
        RunPlan {
            revision,
            steps: stages
                .iter()
                .enumerate()
                .map(|(i, &status)| PlanStep {
                    text: format!("Step {}", i + 1),
                    status,
                })
                .collect(),
        }
    }

    #[test]
    fn collapsed_prefers_running_then_pending_and_replaces_live_data() {
        let mut view = State::default();
        let first = plan(1, &[Pending, Running, Completed]);
        view.observe(Some(&first));
        assert_eq!(view.visible_steps(), &first.steps[1..2]);
        view.toggle();
        assert_eq!(view.visible_steps(), &first.steps);
        let second = plan(2, &[Completed, Completed, Pending]);
        view.observe(Some(&second));
        assert_eq!(view.visible_steps(), &second.steps);
        view.toggle();
        assert_eq!(view.visible_steps(), &second.steps[2..]);
        view.observe(Some(&plan(3, &[Completed, Completed, Completed])));
        assert!(view.visible_steps().is_empty());
    }

    #[test]
    fn progress_counts_only_finished_steps_and_uses_distinct_status_markers() {
        let mut view = State::default();
        view.observe(Some(&plan(1, &[Completed, Running, Pending])));
        let progress = Completion::for_steps(&view.plan.as_ref().unwrap().steps);
        assert_eq!(progress.label(), "1/3");
        assert!(!progress.all_done());
        assert_eq!(
            step_marker(view.visible_steps()[0].status),
            ("⊙", "Running")
        );

        view.observe(Some(&plan(2, &[Completed, Completed, Completed])));
        let progress = Completion::for_steps(&view.plan.as_ref().unwrap().steps);
        assert_eq!(progress.label(), "3/3");
        assert!(progress.all_done());
        assert!(view.visible_steps().is_empty());
        view.toggle();
        assert_eq!(
            step_marker(view.visible_steps()[0].status),
            ("✓", "Completed")
        );
        assert_eq!(step_marker(Pending), ("○", "Pending"));
        assert!(!Completion::for_steps(&[]).all_done());
    }

    #[test]
    fn absent_or_stale_snapshots_cannot_replace_tasks_or_revive_closed_attempt() {
        let mut view = State::default();
        let recent = plan(2, &[Running]);
        view.observe(Some(&recent));
        view.observe(None);
        view.observe(Some(&plan(1, &[Pending])));
        view.observe(Some(&plan(2, &[Completed])));
        assert_eq!(view.visible_steps(), &recent.steps);
        view.close();
        view.observe(Some(&plan(3, &[Completed, Running])));
        view.toggle();
        assert!(view.plan.is_none());
        assert!(!view.expanded);
    }
}
