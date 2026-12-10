use creabim_core::ElementId;
use creabim_geom::scene::{build_scene, build_scene_for_exchange};

#[test]
fn nested_through_cuts_keep_the_curved_slab_closed() {
    let source = include_str!("fixtures/curved_slab_through_cuts.ifc");
    let imported = creabim_ifc::import_ifc(source).unwrap();
    let slab = ElementId::from_ifc_guid("0000000000000000000003").unwrap();

    // A 12 × 8 m rectangle with a 6 × 5 m notch and a circular crown
    // of radius 10 m. The openings remove 2.4, 1.4 and 2.8 m².
    let sweep = 2.0 * (6.0_f64 / 10.0).asin();
    let cap_area = 96.0 - 30.0 + 50.0 * (sweep - sweep.sin()) - 6.6;

    for scene in [
        build_scene_for_exchange(&imported.model),
        build_scene(&imported.model),
    ] {
        let mesh = &scene.iter().find(|item| item.id == slab).unwrap().mesh;
        let top_y = mesh.positions.iter().map(|p| p[1]).fold(0.0, f32::max);
        assert!(top_y > 9.99, "the circular crown was lost: y={top_y}");
        for z in [0.0, 0.4] {
            let area: f64 = mesh
                .indices
                .chunks_exact(3)
                .map(|t| [t[0], t[1], t[2]].map(|i| mesh.positions[i as usize].map(f64::from)))
                .filter(|t| t.iter().all(|p| (p[2] - z).abs() < 1e-6))
                .map(|[a, b, c]| {
                    ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() * 0.5
                })
                .sum();
            // Allow the polygonal approximation of the circular crown.
            assert!(
                (area - cap_area).abs() < 0.12,
                "cap at z={z}: {area} m², expected {cap_area} m²"
            );
        }
        assert!(mesh.is_closed());
    }
}
