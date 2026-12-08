use gpui::{
    Anchor, App, Entity, IntoElement, ParentElement, Pixels, RenderOnce, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use std::time::Duration;

use crate::monitor::FpsMonitor;

const MARGIN: Pixels = px(12.);

/// 绝对定位浮层，父元素必须是 `relative()`。
#[derive(IntoElement)]
pub struct FpsOverlay {
    monitor: Entity<FpsMonitor>,
    anchor: Anchor,
    frame_budget: Option<Duration>,
}

impl FpsOverlay {
    pub fn new(monitor: &Entity<FpsMonitor>) -> Self {
        Self {
            monitor: monitor.clone(),
            anchor: Anchor::TopRight,
            frame_budget: None,
        }
    }

    pub fn anchor(mut self, anchor: Anchor) -> Self {
        self.anchor = anchor;
        self
    }

    pub fn frame_budget(mut self, budget: Duration) -> Self {
        self.frame_budget = Some(budget);
        self
    }
}

impl RenderOnce for FpsOverlay {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        if let Some(budget) = self.frame_budget {
            self.monitor
                .update(cx, |monitor, _| monitor.set_frame_budget(budget));
        }
        let margin = MARGIN;

        div()
            .absolute()
            .flex()
            .map(|this| match self.anchor {
                Anchor::TopLeft => this.top(margin).left(margin),
                Anchor::TopRight => this.top(margin).right(margin),
                Anchor::BottomLeft => this.bottom(margin).left(margin),
                Anchor::BottomRight => this.bottom(margin).right(margin),
                Anchor::TopCenter => this.top(margin).left_0().right_0().justify_center(),
                Anchor::BottomCenter => this.bottom(margin).left_0().right_0().justify_center(),
                Anchor::LeftCenter => this.left(margin).top_0().bottom_0().items_center(),
                Anchor::RightCenter => this.right(margin).top_0().bottom_0().items_center(),
            })
            .child(self.monitor)
    }
}
