//! Quantity take-off: what the model is made of, measured.
//!
//! Every wall, slab, roof, ceiling, column, beam and footing gives one
//! line per material it is built of (and every door, window, object,
//! stair, railing and mass one line, as pieces, lengths or volumes): a layered element one line for each
//! layer of its assembly (air gaps left out), anything else one line for
//! its own material. Each line has an area (a wall's face less its
//! openings, a slab's or ceiling's plan area, a roof's slope area), a
//! volume, a length for walls, columns, beams and strip footings, and a
//! count.
//!
//! A material can carry a [`Rate`]: a price for each square metre, cubic
//! metre, metre or piece. Totals by material then cost themselves out.
//! Rates are plain numbers in whatever currency the project is priced in.

use crate::{assembly_of, ElementId, ElementKind, FootingKind, LayerFunction, Model};
use serde::{Deserialize, Serialize};

/// What a rate is priced per.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateUnit {
    /// Per square metre of area.
    #[default]
    Area,
    /// Per cubic metre.
    Volume,
    /// Per metre of length.
    Length,
    /// Per piece.
    Each,
}

impl RateUnit {
    pub const ALL: [RateUnit; 4] = [
        RateUnit::Area,
        RateUnit::Volume,
        RateUnit::Length,
        RateUnit::Each,
    ];

    /// "per m²".
    pub fn label(self) -> &'static str {
        match self {
            RateUnit::Area => "per m²",
            RateUnit::Volume => "per m³",
            RateUnit::Length => "per m",
            RateUnit::Each => "each",
        }
    }

    /// The quantity of `q` this unit prices.
    pub fn of(self, q: &Quantity) -> f64 {
        match self {
            RateUnit::Area => q.area,
            RateUnit::Volume => q.volume,
            RateUnit::Length => q.length,
            RateUnit::Each => q.count as f64,
        }
    }
}

/// A material's price: `amount` for each `per`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    pub amount: f64,
    #[serde(default)]
    pub per: RateUnit,
}

/// Measured amounts, in metres, square metres and cubic metres.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Quantity {
    pub area: f64,
    pub volume: f64,
    pub length: f64,
    pub count: usize,
}

impl Quantity {
    fn add(&mut self, o: &Quantity) {
        self.area += o.area;
        self.volume += o.volume;
        self.length += o.length;
        self.count += o.count;
    }
}

/// One material of one element.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub element: ElementId,
    /// "Walls", "Slabs", "Roofs", "Ceilings", "Columns", "Beams", "Footings",
    /// "Doors", "Windows", "Objects", "Stairs", "Railings", "Masses".
    pub category: &'static str,
    pub level: Option<ElementId>,
    pub material: Option<ElementId>,
    /// The layer of the element's assembly, counted from its exterior
    /// face or top, and what it does; `None` for an element of one
    /// material.
    pub layer: Option<(usize, LayerFunction)>,
    /// Thickness of the layer, or of the element, metres.
    pub thickness: f64,
    pub quantity: Quantity,
}

/// Every take-off line of the model, element by element in model order.
pub fn lines(model: &Model) -> Vec<Line> {
    let mut out = Vec::new();
    // Layer and finish materials are soft references. A missing material
    // belongs in the same unassigned row as an element without a material.
    let is_material = |id: &ElementId| {
        matches!(
            model.get(*id).map(|e| &e.kind),
            Some(ElementKind::Material(_))
        )
    };
    // strip footings and wall ends as joined, worked out once
    let strips = crate::footing::strip_outlines(model);
    let joins = crate::wall_joins(model);
    for e in model.iter() {
        // the measure of the whole element and its thickness
        let (category, level, whole, thickness) = match &e.kind {
            ElementKind::Wall(w) => {
                let openings: f64 = model
                    .dependents(e.id)
                    .into_iter()
                    .filter_map(|d| match &model.get(d)?.kind {
                        ElementKind::Opening(o) => Some(o.width * o.height),
                        _ => None,
                    })
                    .sum();
                // measured on its joined footprint, so where two walls meet
                // the corner is counted once (A7-13)
                let along = joins
                    .get(&e.id)
                    .map(|ends| crate::polygon::signed_area2(&ends.footprint(w)).abs() / 2.0)
                    .filter(|a| *a > 0.0 && w.thickness > 0.0)
                    .map_or(w.length(), |a| a / w.thickness);
                let area = (along * w.height - openings).max(0.0);
                (
                    "Walls",
                    w.level,
                    Quantity {
                        area,
                        volume: area * w.thickness,
                        length: w.length(),
                        count: 1,
                    },
                    w.thickness,
                )
            }
            ElementKind::Slab(s) => {
                let area = s.area();
                (
                    "Slabs",
                    s.level,
                    Quantity {
                        area,
                        volume: area * s.thickness,
                        length: 0.0,
                        count: 1,
                    },
                    s.thickness,
                )
            }
            ElementKind::Roof(r) => {
                // each face's plan area, tilted up its slope
                let area: f64 = r
                    .faces()
                    .iter()
                    .map(|f| {
                        let plan = crate::polygon::signed_area2(&f.outline).abs() / 2.0;
                        plan * (1.0 + f.g.length_squared()).sqrt()
                    })
                    .sum();
                (
                    "Roofs",
                    r.level,
                    Quantity {
                        area,
                        volume: area * r.thickness,
                        length: 0.0,
                        count: 1,
                    },
                    r.thickness,
                )
            }
            ElementKind::Ceiling(c) => {
                let outline = c.outline(model).unwrap_or_default();
                let area = crate::polygon::signed_area2(&outline).abs() / 2.0;
                (
                    "Ceilings",
                    c.level,
                    Quantity {
                        area,
                        volume: area * c.thickness,
                        length: 0.0,
                        count: 1,
                    },
                    c.thickness,
                )
            }
            ElementKind::Column(c) => {
                let height = c.height_in(model);
                (
                    "Columns",
                    c.level,
                    Quantity {
                        area: 0.0,
                        volume: c.profile.area() * height,
                        length: height,
                        count: 1,
                    },
                    0.0,
                )
            }
            ElementKind::Beam(b) => (
                "Beams",
                b.level,
                Quantity {
                    area: 0.0,
                    volume: b.width * b.depth * b.length(),
                    length: b.length(),
                    count: 1,
                },
                0.0,
            ),
            ElementKind::Footing(f) => {
                let (area, length) = match f.kind {
                    // its outline as joined: corners and overlaps counted once (A7-12)
                    FootingKind::Strip => {
                        let (a, b) = f.line(model);
                        let area = strips
                            .get(&e.id)
                            .map(|ps| {
                                ps.iter()
                                    .map(|p| crate::polygon::signed_area2(p).abs() / 2.0)
                                    .sum()
                            })
                            .unwrap_or(a.distance(b) * f.width);
                        (area, a.distance(b))
                    }
                    FootingKind::Pad => (
                        crate::polygon::signed_area2(&f.pad_outline(model)).abs() / 2.0,
                        0.0,
                    ),
                };
                (
                    "Footings",
                    f.level,
                    Quantity {
                        area,
                        volume: area * f.thickness,
                        length,
                        count: 1,
                    },
                    f.thickness,
                )
            }
            // doors and windows: pieces, with their size as area (A7-13)
            ElementKind::Opening(o) if o.kind != crate::OpeningKind::Hole => {
                let Some(ElementKind::Wall(host)) = model.get(o.host).map(|h| &h.kind) else {
                    continue;
                };
                (
                    if o.kind == crate::OpeningKind::Door {
                        "Doors"
                    } else {
                        "Windows"
                    },
                    host.level,
                    Quantity {
                        area: o.width * o.height,
                        volume: 0.0,
                        length: 0.0,
                        count: 1,
                    },
                    0.0,
                )
            }
            // furniture and fixtures: pieces
            ElementKind::Object(o) => (
                "Objects",
                o.level,
                Quantity {
                    count: 1,
                    ..Default::default()
                },
                0.0,
            ),
            // a stair: its structure, by how it is built, and its run;
            // its finishes are lines of their own (below)
            ElementKind::Stair(st) => {
                let q = st.quantities(st.rise(model));
                (
                    "Stairs",
                    st.level,
                    Quantity {
                        area: q.treads,
                        volume: q.structure,
                        length: q.run,
                        count: 1,
                    },
                    st.waist,
                )
            }
            // a railing: its length
            ElementKind::Railing(r) => {
                let path = r.path_in(model);
                let mut length: f64 = path.windows(2).map(|w| w[0].distance(w[1])).sum();
                // up both arms of a split stair
                if let Some(ElementKind::Stair(st)) =
                    r.stair.and_then(|sd| model.get(sd.stair)).map(|e| &e.kind)
                {
                    if st.mirror(st.rise(model)).is_some() {
                        length *= 2.0;
                    }
                }
                (
                    "Railings",
                    r.level,
                    Quantity {
                        length,
                        count: 1,
                        ..Default::default()
                    },
                    0.0,
                )
            }
            // a mass: its volume as modelled, modifiers and scale included
            ElementKind::FreeMesh(m) => {
                let Some(level) = m.level else {
                    continue;
                };
                let volume = m.evaluated().mesh.volume().abs() * m.scale.powi(3);
                (
                    "Masses",
                    level,
                    Quantity {
                        volume,
                        count: 1,
                        ..Default::default()
                    },
                    0.0,
                )
            }
            _ => continue,
        };
        let layered = match &e.kind {
            ElementKind::Wall(_) | ElementKind::Slab(_) | ElementKind::Roof(_) => {
                assembly_of(model, e)
            }
            _ => None,
        };
        if let Some((_, asm)) = layered {
            for (i, l) in asm.layers.iter().enumerate() {
                if l.function == LayerFunction::AirGap && l.material.is_none() {
                    continue;
                }
                out.push(Line {
                    element: e.id,
                    category,
                    level: Some(level),
                    material: l.material.filter(is_material),
                    layer: Some((i, l.function)),
                    thickness: l.thickness,
                    quantity: Quantity {
                        volume: whole.area * l.thickness,
                        ..whole
                    },
                });
            }
        } else {
            out.push(Line {
                element: e.id,
                category,
                level: Some(level),
                material: crate::material_of(model, e).map(|(m, _)| m.id),
                layer: None,
                thickness,
                quantity: whole,
            });
        }
        // a stair's finishes: the treads' (landings and winders too) and
        // the risers', each in its own material
        if let ElementKind::Stair(st) = &e.kind {
            let f = st.finish;
            let q = st.quantities(st.rise(model));
            let finishes = [
                (1, f.tread(), f.tread_material, q.treads),
                (2, f.riser(st.build), f.riser_material, q.risers),
            ];
            for (i, t, material, area) in finishes {
                if t > 1e-9 && area > 1e-9 {
                    out.push(Line {
                        element: e.id,
                        category,
                        level: Some(level),
                        material: material.filter(is_material),
                        layer: Some((i, LayerFunction::Finish)),
                        thickness: t,
                        quantity: Quantity {
                            area,
                            volume: area * t,
                            ..Default::default()
                        },
                    });
                }
            }
        }
    }
    out
}

/// The quantities of one material, or of one level, added up.
#[derive(Clone, Debug, PartialEq)]
pub struct Total {
    /// The material, or the level; `None` for lines without one.
    pub key: Option<ElementId>,
    pub quantity: Quantity,
    /// How many elements it is in (an element counts once even with two
    /// layers of it).
    pub elements: usize,
    /// The material's rate, and what it comes to.
    pub rate: Option<Rate>,
    pub cost: Option<f64>,
}

fn total_by(
    model: &Model,
    lines: &[Line],
    key: impl Fn(&Line) -> Option<ElementId>,
    priced: bool,
) -> Vec<Total> {
    let mut order: Vec<Option<ElementId>> = Vec::new();
    let mut sums: std::collections::HashMap<Option<ElementId>, (Quantity, Vec<ElementId>)> =
        Default::default();
    for l in lines {
        let k = key(l);
        let entry = sums.entry(k).or_insert_with(|| {
            order.push(k);
            Default::default()
        });
        entry.0.add(&l.quantity);
        if !entry.1.contains(&l.element) {
            entry.1.push(l.element);
        }
    }
    order
        .into_iter()
        .map(|k| {
            let (mut quantity, elements) = sums.remove(&k).unwrap_or_default();
            // a piece is an element, not a layer of one
            quantity.count = elements.len();
            let rate = if priced {
                k.and_then(|m| rate_of(model, m))
            } else {
                None
            };
            let cost = rate.map(|r| r.amount * r.per.of(&quantity));
            Total {
                key: k,
                quantity,
                elements: elements.len(),
                rate,
                cost,
            }
        })
        .collect()
}

/// The rate set on material `id`.
pub fn rate_of(model: &Model, id: ElementId) -> Option<Rate> {
    match &model.get(id)?.kind {
        ElementKind::Material(m) => m.rate,
        _ => None,
    }
}

/// Totals for each material, in the order they first appear, priced by
/// each material's rate.
pub fn by_material(model: &Model, lines: &[Line]) -> Vec<Total> {
    total_by(model, lines, |l| l.material, true)
}

/// Totals for each level, lowest first. Their cost is the sum of the
/// priced lines on that level.
pub fn by_level(model: &Model, lines: &[Line]) -> Vec<Total> {
    let mut totals = total_by(model, lines, |l| l.level, false);
    for t in &mut totals {
        let mut pieces = std::collections::HashSet::new();
        t.cost = lines
            .iter()
            .filter(|l| l.level == t.key)
            .filter_map(|l| {
                let material = l.material?;
                let r = rate_of(model, material)?;
                if r.per == RateUnit::Each {
                    // Match by_material even when several layers share a material.
                    return pieces.insert((l.element, material)).then_some(r.amount);
                }
                Some(r.amount * r.per.of(&l.quantity))
            })
            .reduce(|a, b| a + b);
    }
    totals.sort_by(|a, b| {
        let z = |t: &Total| {
            t.key
                .and_then(|l| model.level(l))
                .map_or(f64::NEG_INFINITY, |l| l.elevation)
        };
        z(a).total_cmp(&z(b))
    });
    totals
}

/// What the priced materials of the model come to.
pub fn total_cost(model: &Model, lines: &[Line]) -> f64 {
    by_material(model, lines)
        .iter()
        .filter_map(|t| t.cost)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::{layered_house, sample_house};
    use crate::{Document, Element, Transaction};

    #[test]
    fn a_plain_wall_measures_its_face_less_openings_and_its_volume() {
        let model = sample_house();
        let all = lines(&model);
        let (e, w) = model
            .iter()
            .find_map(|e| match &e.kind {
                ElementKind::Wall(w) => Some((e, w)),
                _ => None,
            })
            .unwrap();
        let mine: Vec<&Line> = all.iter().filter(|l| l.element == e.id).collect();
        assert_eq!(mine.len(), 1);
        let q = mine[0].quantity;
        assert!(q.area <= w.length() * w.height + 1e-9);
        assert!((q.volume - q.area * w.thickness).abs() < 1e-9);
        assert!((q.length - w.length()).abs() < 1e-9);
        assert_eq!(q.count, 1);
        assert_eq!(mine[0].category, "Walls");
    }

    #[test]
    fn a_layered_wall_gives_a_line_per_layer_whose_volumes_add_up() {
        let model = layered_house();
        let all = lines(&model);
        let (e, asm) = model
            .iter()
            .find_map(|e| match &e.kind {
                ElementKind::Wall(_) => assembly_of(&model, e).map(|(_, a)| (e, a.clone())),
                _ => None,
            })
            .expect("the layered house has a layered wall");
        let mine: Vec<&Line> = all.iter().filter(|l| l.element == e.id).collect();
        let solid = asm
            .layers
            .iter()
            .filter(|l| !(l.function == LayerFunction::AirGap && l.material.is_none()))
            .count();
        assert_eq!(mine.len(), solid);
        let area = mine[0].quantity.area;
        for l in &mine {
            assert!(
                (l.quantity.area - area).abs() < 1e-9,
                "each layer covers the face"
            );
            assert!((l.quantity.volume - area * l.thickness).abs() < 1e-9);
            assert!(l.layer.is_some());
        }
    }

    #[test]
    fn rates_cost_out_totals_by_material_and_by_level() {
        let mut doc = Document::from_model(sample_house());
        let all = lines(doc.model());
        let walls = all.iter().find(|l| l.category == "Walls").unwrap();
        let brick = walls.material.expect("the sample walls have a material");
        // 45 for each square metre of it
        let mut m: Element = doc.model().get(brick).unwrap().clone();
        if let ElementKind::Material(mat) = &mut m.kind {
            mat.rate = Some(Rate {
                amount: 45.0,
                per: RateUnit::Area,
            });
        }
        doc.commit(Transaction::new("Rate").replace(doc.model().get(brick).unwrap().clone(), m))
            .unwrap();
        let model = doc.model();
        let all = lines(model);
        let totals = by_material(model, &all);
        let t = totals.iter().find(|t| t.key == Some(brick)).unwrap();
        let area: f64 = all
            .iter()
            .filter(|l| l.material == Some(brick))
            .map(|l| l.quantity.area)
            .sum();
        assert!((t.quantity.area - area).abs() < 1e-9);
        assert!((t.cost.unwrap() - 45.0 * area).abs() < 1e-6);
        // unpriced materials cost nothing
        assert!(totals
            .iter()
            .filter(|t| t.key != Some(brick))
            .all(|t| t.cost.is_none()));
        // the levels' costs add up to the whole
        let levels = by_level(model, &all);
        let sum: f64 = levels.iter().filter_map(|t| t.cost).sum();
        assert!((sum - total_cost(model, &all)).abs() < 1e-6);
        assert!(levels.len() >= 2);
    }

    #[test]
    fn a_wall_layer_with_a_deleted_material_is_unassigned() {
        let mut model = layered_house();
        let mut layer = lines(&model)
            .into_iter()
            .find(|l| l.category == "Walls" && l.layer.is_some() && l.material.is_some())
            .unwrap();
        let id = layer.material.take().unwrap();
        model.remove(id).unwrap();
        let after = lines(&model);
        assert!(after.contains(&layer));
        assert!(by_material(&model, &after)
            .iter()
            .all(|t| t.key != Some(id)));
    }

    #[test]
    fn repeated_layers_cost_one_piece_per_element_on_each_level() {
        let mut doc = Document::from_model(layered_house());
        let plaster = doc
            .model()
            .iter()
            .find(|e| e.name == "Plaster, gypsum")
            .unwrap()
            .id;
        doc.edit(plaster, "Price plaster", |e| {
            if let ElementKind::Material(m) = &mut e.kind {
                m.rate = Some(Rate {
                    amount: 9.0,
                    per: RateUnit::Each,
                });
            }
        })
        .unwrap();
        let model = doc.model();
        let lines = lines(model);
        // The ground floor partition has plaster on both sides.
        let levels = by_level(model, &lines);
        assert_eq!(levels[0].cost, Some(5.0 * 9.0));
        assert_eq!(levels[1].cost, Some(4.0 * 9.0));
        assert_eq!(total_cost(model, &lines), 9.0 * 9.0);
    }

    #[test]
    fn a_rate_survives_saving_and_a_material_without_one_saves_as_before() {
        let r = Rate {
            amount: 12.5,
            per: RateUnit::Volume,
        };
        let text = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Rate>(&text).unwrap(), r);
        let plain = serde_json::to_string(&crate::Material::default()).unwrap();
        assert!(!plain.contains("rate"));
    }

    /// Doors, windows, objects, the stair and the railings are in the
    /// take-off now, each element once (A7-13).
    #[test]
    fn a_stair_takes_off_its_structure_and_each_finish() {
        use crate::members::{StairBuild, StairFinish};
        let lv = crate::Element::new(
            "L0",
            ElementKind::Level(crate::Level {
                elevation: 0.0,
                height: 3.0,
            }),
        );
        let mut s = crate::Stair::new(lv.id, glam::DVec2::ZERO, 0.0);
        s.finish = StairFinish {
            tread: 0.02,
            riser: 0.01,
            ..Default::default()
        };
        let lines_of = |s: &crate::Stair| {
            let m = Model::from_elements([
                lv.clone(),
                crate::Element::new("S", ElementKind::Stair(s.clone())),
            ])
            .unwrap();
            lines(&m)
        };
        let l = lines_of(&s);
        assert_eq!(l.len(), 3, "{l:?}");
        // 16 treads of 280 by 1 m, each running 10 mm out over the riser
        // finish; 17 risers of (176 - 20) mm by 1 m
        let r = 3.0 / 17.0;
        assert!((l[1].quantity.area - 16.0 * 0.29).abs() < 1e-6);
        assert!((l[2].quantity.area - 17.0 * (r - 0.02)).abs() < 1e-6);
        assert_eq!(l[1].layer, Some((1, LayerFunction::Finish)));
        // concrete: the waist and the steps' triangles
        let slope = (4.48f64.powi(2) + (16.0 * r).powi(2)).sqrt();
        let want = 0.15 * slope + 16.0 * 0.28 * r / 2.0;
        assert!(
            (l[0].quantity.volume - want).abs() < 1e-6,
            "{}",
            l[0].quantity.volume
        );
        // Deleted or invalid finish materials must not create phantom rows.
        s.finish.tread_material = Some(ElementId::new());
        s.finish.riser_material = Some(lv.id);
        assert!(lines_of(&s).iter().all(|line| line.material.is_none()));
        // on stringers: far less, and no risers to finish
        s.build = StairBuild::Stringers;
        let l = lines_of(&s);
        assert_eq!(l.len(), 2);
        assert!(l[0].quantity.volume < 0.4 * want);
    }

    #[test]
    fn the_starter_house_counts_its_openings_objects_stair_and_railings() {
        let model = crate::starter::starter_house();
        let all = lines(&model);
        let count = |cat: &str| all.iter().filter(|l| l.category == cat).count();
        let kinds = |k: crate::OpeningKind| {
            model
                .iter()
                .filter(|e| matches!(&e.kind, ElementKind::Opening(o) if o.kind == k))
                .count()
        };
        assert_eq!(count("Doors"), kinds(crate::OpeningKind::Door));
        assert_eq!(count("Windows"), kinds(crate::OpeningKind::Window));
        assert!(count("Doors") > 0 && count("Windows") > 0);
        assert_eq!(count("Stairs"), 1);
        assert!(count("Railings") >= 1);
        assert!(count("Objects") >= 100);
        for l in all.iter().filter(|l| l.category == "Stairs") {
            assert!(
                l.quantity.volume > 0.5 && l.quantity.length > 2.0,
                "{:?}",
                l.quantity
            );
        }
        for l in all.iter().filter(|l| l.category == "Railings") {
            assert!(l.quantity.length > 0.5);
        }
    }

    /// Two walls meeting at a corner: their volumes add up to the walls'
    /// footprint, the corner counted once (it was counted twice, or not
    /// at all, by centreline length times thickness).
    #[test]
    fn walls_meeting_at_a_corner_count_it_once() {
        let mut doc = Document::from_model(sample_house());
        let level = doc.model().levels().next().unwrap().0.id;
        let a = Element::new(
            "A",
            ElementKind::Wall(crate::Wall::new(
                level,
                glam::DVec2::new(50.0, 0.0),
                glam::DVec2::new(54.0, 0.0),
                0.3,
                3.0,
            )),
        );
        let b = Element::new(
            "B",
            ElementKind::Wall(crate::Wall::new(
                level,
                glam::DVec2::new(54.0, 0.0),
                glam::DVec2::new(54.0, 3.0),
                0.3,
                3.0,
            )),
        );
        let (ia, ib) = (a.id, b.id);
        doc.commit(Transaction::new("corner").insert(a).insert(b))
            .unwrap();
        let all = lines(doc.model());
        let vol: f64 = all
            .iter()
            .filter(|l| l.element == ia || l.element == ib)
            .map(|l| l.quantity.volume)
            .sum();
        // the L's footprint: 4.15 x 0.3 along x, plus 3.15 x 0.3 up y, less
        // the 0.3 x 0.3 square both would share
        let footprint = 4.15 * 0.3 + 3.15 * 0.3 - 0.3 * 0.3;
        assert!(
            (vol - footprint * 3.0).abs() < 1e-6,
            "walls {vol:.4} m3, footprint {:.4} m3",
            footprint * 3.0
        );
    }
}
