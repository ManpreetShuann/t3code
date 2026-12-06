//! Inert task summary attached to one generated Preview attempt.

use gpui::{Context, Div, Window, div, prelude::*, px, rgb, rgba};

use crate::{
    appearance::Palette,
    project_chat_data::{PlanStep, PlanStepStatus, RunPlan},
};

use super::{ProjectView, control};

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
        let Some(plan) = &self.plan else { return &[] };
        if self.expanded {
            return &plan.steps;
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
        current.map_or(&[], |index| &plan.steps[index..=index])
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
        let done = plan
            .steps
            .iter()
            .filter(|step| step.status == PlanStepStatus::Completed)
            .count();
        let label = if self.expanded { "Collapse" } else { "Expand" };
        let toggle = control(
            palette,
            "project-chat-plan-toggle",
            format!("{label} tasks · {done}/{}", plan.steps.len()).into(),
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
                        .child(toggle),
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
                        .children(steps.iter().map(|step| {
                            let (label, color) = match step.status {
                                PlanStepStatus::Pending => ("Pending", palette.muted),
                                PlanStepStatus::Running => ("Running", palette.action),
                                PlanStepStatus::Completed => ("Completed", palette.positive),
                            };
                            div()
                                .flex()
                                .items_start()
                                .gap_2()
                                .py_1()
                                .min_w_0()
                                .text_xs()
                                .child(div().flex_shrink_0().text_color(rgb(color)).child(label))
                                .child(div().flex_1().min_w_0().child(step.text.clone()))
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PlanStepStatus::{Completed, Pending, Running};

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
