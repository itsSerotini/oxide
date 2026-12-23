//! Transition and animation events, fired from the broker's restyle diff.
//!
//! Oxide doesn't animate values yet: a restyle jumps straight to the new style. But
//! pages often wait for `transitionend`/`animationend` before going on (YouTube's guide
//! drawer, menus, dialogs), and waited forever. So whenever a snapshot restyles, the
//! broker compares each element's old and new style: a transitionable property that
//! changed under a `transition` with a positive duration schedules `transitionrun` (now),
//! `transitionstart` (after the delay) and `transitionend` (after delay + duration); an
//! animation name that appears, for `@keyframes` that exist, schedules `animationstart`
//! and, for a finite iteration count, `animationend`. The broker sends each event to the
//! page when it's due ([`HostMsg::Motion`]), and the page dispatches it.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use oxide_css::{Styles, Stylesheet};
use oxide_html::{Document, NodeId};

use crate::ipc::HostMsg;

/// Pending events per page, at most (a page restyling thousands of transitioning
/// elements in a loop can't grow this without bound).
const MAX_PENDING: usize = 10_000;

#[derive(Debug, Clone, PartialEq)]
struct Scheduled {
    due: Instant,
    node: NodeId,
    event: &'static str,
    /// The property (transitions) or animation name.
    name: String,
    elapsed: f32,
}

#[derive(Default)]
pub(crate) struct Scheduler {
    pending: Vec<Scheduled>,
    /// The `@keyframes` names of the page's sheets, keyed by the sheet list's address.
    keyframes: Option<(usize, HashSet<String>)>,
}

impl Scheduler {
    /// Schedules the events a restyle from `old` to `new` starts. `old` is `None` for the
    /// page as loaded (only animations start then).
    pub(crate) fn restyled(
        &mut self,
        now: Instant,
        old: Option<&Styles>,
        new: &Styles,
        doc: &Document,
        sheets: &std::sync::Arc<Vec<Stylesheet>>,
    ) {
        let key = std::sync::Arc::as_ptr(sheets) as usize;
        if self.keyframes.as_ref().is_none_or(|(k, _)| *k != key) {
            let refs: Vec<&Stylesheet> = sheets.iter().collect();
            self.keyframes = Some((key, oxide_css::motion::keyframe_names(&refs)));
        }
        let Some((_, keyframes)) = &self.keyframes else { return };
        let mut added = Vec::new();
        for i in 0..doc.len() as u32 {
            let id = NodeId(i);
            let Some(new_style) = new.get_arc(id) else { continue };
            let old_style = old.and_then(|o| o.get_arc(id));
            if old_style.is_some_and(|o| std::sync::Arc::ptr_eq(o, new_style)) {
                continue;
            }
            // Elements nothing animates, or that left the document, start nothing.
            if new_style.motion.is_static() || !doc.is_connected(id) {
                continue;
            }
            if let Some(old_style) = old_style {
                for t in oxide_css::motion::transitions(old_style, new_style) {
                    // A property transitioning again restarts: its pending events go.
                    self.pending.retain(|s| !(s.node == id && s.name == t.property && s.event.starts_with("transition")));
                    let start = now + secs(t.delay);
                    added.push(Scheduled { due: now, node: id, event: "transitionrun", name: t.property.clone(), elapsed: 0.0 });
                    added.push(Scheduled { due: start, node: id, event: "transitionstart", name: t.property.clone(), elapsed: 0.0 });
                    added.push(Scheduled {
                        due: start + secs(t.duration),
                        node: id,
                        event: "transitionend",
                        name: t.property,
                        elapsed: t.duration,
                    });
                }
            }
            for a in oxide_css::motion::started_animations(old_style.map(|s| &**s), new_style, keyframes) {
                let start = now + secs(a.delay);
                added.push(Scheduled { due: start, node: id, event: "animationstart", name: a.name.clone(), elapsed: 0.0 });
                if a.iterations.is_finite() {
                    let total = a.duration * a.iterations;
                    added.push(Scheduled { due: start + secs(total), node: id, event: "animationend", name: a.name, elapsed: total });
                }
            }
        }
        let room = MAX_PENDING.saturating_sub(self.pending.len());
        self.pending.extend(added.into_iter().take(room));
    }

    /// When the next event is due.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.pending.iter().map(|s| s.due).min()
    }

    /// The events due at `now`, in order, as messages for the page.
    pub(crate) fn take_due(&mut self, now: Instant) -> Vec<HostMsg> {
        let mut due: Vec<Scheduled> = Vec::new();
        self.pending.retain(|s| {
            if s.due <= now {
                due.push(s.clone());
                false
            } else {
                true
            }
        });
        // Stable: events scheduled together keep their order (run, start, end).
        due.sort_by_key(|s| s.due);
        due.into_iter().map(|s| HostMsg::Motion { node: s.node, event: s.event.to_string(), name: s.name, elapsed: s.elapsed }).collect()
    }
}

fn secs(s: f32) -> Duration {
    // A NaN is no time at all.
    Duration::try_from_secs_f32(s.clamp(0.0, 3600.0)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_css::{StyleContext, compute_styles, parse_stylesheet};

    fn events(msgs: Vec<HostMsg>) -> Vec<(String, String)> {
        msgs.into_iter()
            .map(|m| match m {
                HostMsg::Motion { event, name, .. } => (event, name),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_class_change_schedules_transition_events_then_animations() {
        let sheets = std::sync::Arc::new(vec![parse_stylesheet(
            "@keyframes pop { to { opacity: 1 } } .t { transition: opacity 100ms 50ms } .t.on { opacity: 0 } .on.a { animation: pop 200ms }",
        )]);
        let refs: Vec<&Stylesheet> = sheets.iter().collect();
        let before = oxide_html::parse("<div class=t></div>");
        let after = oxide_html::parse("<div class='t on a'></div>");
        let ctx = StyleContext::default();
        let (old, new) = (compute_styles(&before, &refs, &ctx), compute_styles(&after, &refs, &ctx));
        let mut s = Scheduler::default();
        let t0 = Instant::now();
        s.restyled(t0, Some(&old), &new, &after, &sheets);
        assert_eq!(events(s.take_due(t0)), [("transitionrun".to_string(), "opacity".to_string()), ("animationstart".into(), "pop".into())]);
        let next = s.next_due().unwrap() - t0;
        assert!(next.abs_diff(Duration::from_millis(50)) < Duration::from_millis(1), "{next:?}");
        assert_eq!(events(s.take_due(t0 + Duration::from_millis(60))), [("transitionstart".to_string(), "opacity".to_string())]);
        assert_eq!(events(s.take_due(t0 + Duration::from_millis(160))), [("transitionend".to_string(), "opacity".to_string())]);
        assert_eq!(events(s.take_due(t0 + Duration::from_millis(210))), [("animationend".to_string(), "pop".to_string())]);
        assert_eq!(s.next_due(), None);
        // Restyling to the same style starts nothing.
        s.restyled(t0, Some(&new), &new, &after, &sheets);
        assert_eq!(s.next_due(), None);
    }
}
