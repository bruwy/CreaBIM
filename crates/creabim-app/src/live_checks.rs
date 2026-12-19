//! Run the native checks once and serialize only findings on the requested page.
use creabim_core::{
    checks::{self, Blocks, LayerFit},
    ElementId, Model,
};
use serde_json::{json, Value};

#[derive(PartialEq, Eq, Hash)]
pub(super) enum Issue {
    Blocked(ElementId, ElementId, &'static str),
    Overlap(ElementId, ElementId),
    Stacked(ElementId),
    Layer(ElementId, usize, bool, &'static str, u64),
}

impl Issue {
    pub(super) fn json(self) -> Value {
        match self {
            Self::Blocked(object, opening, blocks) => json!({
                "kind":"blocked_opening", "element_ids":[object, opening], "blocks":blocks
            }),
            Self::Overlap(a, b) => json!({"kind":"overlapping_walls", "element_ids":[a,b]}),
            Self::Stacked(id) => json!({"kind":"stacked_copy", "element_ids":[id]}),
            Self::Layer(wall, layer, at_end, fit, distance) => json!({
                "kind":"layer_issue", "element_ids":[wall], "layer_index":layer,
                "at_end":at_end, "fit":fit, "distance_m":f64::from_bits(distance)
            }),
        }
    }
}

pub(super) fn visit(
    model: &Model,
    kind: Option<&str>,
    mut report: impl FnMut(Issue),
) -> Result<(), String> {
    let mut ran = false;
    let mut requested = |name| {
        let run = kind.is_none_or(|k| k == name);
        ran |= run;
        run
    };
    if requested("blocked_opening") {
        for c in checks::objects_in_openings(model) {
            let blocks = match c.blocks {
                Blocks::Opening => "opening",
                Blocks::Swing => "swing",
            };
            report(Issue::Blocked(c.object, c.opening, blocks));
        }
    }
    if requested("overlapping_walls") {
        for (a, b) in checks::overlapping_walls(model) {
            report(Issue::Overlap(a, b));
        }
    }
    if requested("stacked_copy") {
        for id in checks::stacked_copies(model) {
            report(Issue::Stacked(id));
        }
    }
    if requested("layer_issue") {
        for issue in checks::layer_issues(model) {
            let (fit, distance) = match issue.fit {
                LayerFit::Gap(d) => ("gap", d),
                LayerFit::Overlap(d) => ("overlap", d),
            };
            // Keep the exact distance in the key so a changed gap is a new finding.
            report(Issue::Layer(
                issue.wall,
                issue.layer,
                issue.at_end,
                fit,
                distance.to_bits(),
            ));
        }
    }
    if !ran {
        return Err("Unknown model check kind".into());
    }
    Ok(())
}
