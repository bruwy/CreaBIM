# CreaBIM MCP server

A local MCP server for saved CreaBIM projects and model specifications. It runs over stdio, using the official Python MCP SDK and the existing CreaBIM CLI. An optional experimental bridge can read the current selection, query the open model and edit elements. No account is needed after setup.

## Setup

From the repository root, build the CLI and install the Python dependency in a virtual environment:

```sh
cargo build --locked -p creabim-cli
python3 -m venv tools/mcp/.venv
tools/mcp/.venv/bin/python -m pip install -r tools/mcp/requirements.txt
```

Python 3.10 or newer is required. On Windows use `tools\mcp\.venv\Scripts\python.exe` instead. The server looks for `creabim` on PATH, then in the repository's `target/release` and `target/debug` folders. To select a particular binary, set `CREABIM_CLI` to its full path. Use a CLI built from a compatible CreaBIM version.

In an MCP host that accepts `mcpServers` JSON, add this entry, replacing both paths with absolute paths on your machine:

```json
{
  "mcpServers": {
    "creabim": {
      "command": "/absolute/path/to/CreaBIM/tools/mcp/.venv/bin/python",
      "args": ["/absolute/path/to/CreaBIM/tools/mcp/server.py"],
      "env": {"CREABIM_CLI": "/absolute/path/to/CreaBIM/target/debug/creabim"}
    }
  }
}
```

The host launches the server; it does not print a URL. For a first check, ask the client to validate `examples/small-house.json`, build it to a **new** `.creabim` file, list its `Wall` elements, and retrieve one by ID. The schema tool describes the supported JSON specification.

## Tools

- `inspect_project(project_path)`: saved project metadata and element count.
- `list_elements(project_path, kind, offset, limit, search)`: paginated IDs, kinds and names. Filters are optional; `kind` is exact, and `search` matches part of a name. SQLite ignores case for ASCII letters only.
- `get_element(project_path, element_id)`: complete stored JSON properties for one element; lengths follow the model's units (normally metres).
- `get_schema()`: JSON schema for a model specification.
- `check_spec(spec_path)`: validate a specification and return any CLI warnings.
- `build_project(spec_path, output_path)`: build a new `.creabim` file and return any warnings. It refuses existing files and SQLite sidecars; it does not overwrite them.

The saved-project tools read format-version 1 `.creabim` databases from disk in SQLite read-only mode. They do not support legacy `.creabim.json` or see unsaved changes. They depend on CreaBIM's current SQLite schema. Use a new output path that no other process is creating or opening at the same time; sidecar checks and creation are not one atomic operation. Creating a project requires hard-link support in the destination filesystem; some removable or network volumes do not support it. The host controls access to local paths: only connect trusted clients and review paths before invoking tools.

## Experimental live bridge

This is a separate, opt-in connection to the running application. Standard builds and the six saved-project tools need no flags or network listener. On macOS or Linux, from the repository root, choose an available local port and launch an app built with `live-mcp`:

```sh
export CREABIM_MCP_PORT=62454
export CREABIM_MCP_TOKEN="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
cargo run --locked -p creabim-app --features live-mcp &
```

Start your MCP host from the same shell so its server inherits both environment variables, and use the configuration above. Keep the token private; do not add it to committed configuration. Both variables must be set when the MCP server starts to expose the live tools. The bridge accepts connections only on `127.0.0.1`; use it only with trusted local clients. Close the app and host to end the session.

- `live_inspect()`: get the open document ID, revision, project path, levels and wall types. Use these IDs and the current revision for the next edit.
- `live_create_level`: create a level and its plan with a name, elevation and height.
- `live_create_column`: add a rectangular column to a level, with an XY position, width, depth and height.
- `live_create_beam`: add a rectangular beam to a level, with XY endpoints, width and depth. The optional top offset is measured below the top of its level.
- `live_create_wall(document_id, expected_revision, level_id, start, end, wall_type_id, thickness, location)`: create a straight wall in the open document. Positions and thickness are in metres. Choose a wall type to use its defaults, or omit it and optionally specify thickness and location; a type cannot be combined with those overrides. Untyped walls default to 0.20 m thickness and Centre location, with the height of the level.

For an untyped wall, use `Centre`, `ExteriorFace`, `InteriorFace`, `CoreCentre`, `CoreExterior` or `CoreInterior` as the location. The two input points lie along that line.

### Read the open model

Start with `live_get_context()`. It reports the document ID, revision, path, unsaved state, focused pane, view, level, phase, selection count and active element ID. The phase follows the focused area's override. In the 3D window the level is the working level. Fields that don't apply are null.

Pass `document_id` and the returned `revision` as `expected_revision` to the next three tools. They read the model in memory, including unsaved edits. If the document or revision changes, get the context again and restart the query.

- `live_get_selection` lists selected elements with the active one last. The response also gives `active_element_id`. Selection and focus can change without changing the model revision.
- `live_query_elements` searches the whole model. Combine an exact `kind`, a name substring (`search`), `level_id`, `type_id` and `material_id`. Kind and name ignore case. Openings follow the host's level. Materials include assembly layers and object parts.
- `live_get_elements` returns full elements in the order of `element_ids` (1 to 200 IDs). A missing ID fails the batch. Request fewer IDs if the reply exceeds the 1 MiB bridge limit.

Selection and search return `elements` with ID, name and kind, plus `matched_count`. Use `offset` (default 0) and `limit` (default 50, maximum 200) to page through them. For example, read the selection, then pass the IDs of the selected walls to `live_get_elements`.

For a spatial search, supply `bounds` as two XYZ corners (minimum and maximum), or `near` as an XYZ point with a non-negative `radius`. All coordinates and distances are in metres. Both tests include their boundaries and use the element's rotation point. A wall crossing the box can be missed if its midpoint lies outside. Elements without a rotation point are skipped. On large projects, narrow the search by kind and level first.

### Element queries and edits

- `live_inspect(offset, limit, kind)` also returns a page of elements. All filters are optional. Use `kind` to match an element type, `offset` to start at a different position and `limit` to retrieve up to 200 entries. The default page contains up to 50 results.
- `live_get_element(document_id, element_id)` reads one element in the open document.
- `live_move_element(document_id, expected_revision, element_id, delta)` applies an XYZ displacement in metres to a wall, slab, column or beam.
- `live_delete_element(document_id, expected_revision, element_id)` deletes a wall, opening, column or beam that has no dependent elements.
- `live_undo(document_id, expected_revision)` undoes the most recent edit, including edits made in the app.

Use IDs from `live_inspect` and the latest revision for each edit. Live edits use the document's undo history. Save in CreaBIM to write edits to disk.

The wall uses the application's native editing and undo history. Save in CreaBIM before opening or creating another project. If the document changes, inspect again before editing. A stale revision is rejected. If a connection fails after sending a command, check the model in the app before retrying because the edit may already have completed.

### Edit walls and openings

Pass `document_id`, `expected_revision` and `element_id` to each update. All lengths are in metres. One edit and its effects on joined elements undo together.

- `live_update_wall` edits a straight wall. Set either or both XY endpoints (`start`, `end`) on the wall's location line, as when drawing it. The stored coordinates in `element.kind.Wall` describe the centreline. Joined walls can follow. Openings in the edited wall keep their offsets from its start.
- Set `base_offset` relative to the level and `height` above the base. If the top is tied to a level, setting the height changes the top offset and keeps the constraint. Set `thickness` only for walls without a layered assembly. Curtain walls, curved walls and walls with attached tops are outside this tool's scope.
- Use `live_update_opening` for a bare wall opening (`Hole`), `live_update_door` for a door and `live_update_window` for a window. Each accepts `width`, `height` and `sill` above the wall base. For position, give either `offset` to the near edge or `center` to the midpoint, measured from the wall start. A width change alone follows the native rule, keeping the centre or the jamb near a wall end where possible.

For example, to make a door 900 mm wide and centre it 2 m along its wall, pass `width=0.9` and `center=2` together. You can change the frame or swing in the same call. Geometry edits require a standalone wall opening and a host without top attachments. An invalid position or overlap rejects the whole edit.

### Rooms, areas and perimeters

Use the `document_id` and current `expected_revision` from `live_inspect(kind="Room")`. XY coordinates and heights are in metres.

- `live_measure_room` takes an `element_id`, or a `level_id` and an interior point `at=[x,y]` to preview an enclosure without placing a room. It returns the outline, bounding element IDs, height, outer perimeter in metres, gross area and net floor area after shaft deductions in m². An unenclosed point or room has `enclosed=false` and null areas and perimeter.
- `live_create_room` takes a `level_id` and either `at` to follow walls and separators or a fixed `boundary` of 3–1000 distinct XY corners. Omit the closing point. The room gets its next number unless supplied. Its plan tags are created in the same undo step.
- `live_update_room` keeps the room ID and omitted properties. Set `at` to follow walls again or `boundary` to change the fixed outline. Both editing tools accept name, number, height, finishes, occupancy and department. Set `auto_height=true` on update to follow the ceiling or storey again.

Area and perimeter follow the geometry. For example, a boundary of `[[0,0],[4,0],[4,3],[0,3]]` gives 12 m² gross and a 14 m perimeter. Measure with the returned room ID and revision after an edit.

### Doors, windows, slabs, stairs and railings

- `live_create_door` and `live_create_window` take a host `wall_id`. Choose a door or window type from `live_inspect` and pass the center measured from the wall start. For explicit dimensions, pass `name`, `offset` to the near edge from the wall start, `width`, `height` and `sill`.
- `live_update_door` and `live_update_window` also edit material, frame and orientation settings. Windows also support editing the pane grid.
- `live_create_slab` takes a level and an XY boundary, with optional name and thickness. `live_update_slab` sets thickness or top offset.
- `live_create_stair` takes a level, starting point and direction point. `live_update_stair` sets a straight stair's width.
- `live_create_railing` takes a level and an XY path. `live_update_railing` sets the height.

Each command uses the active modeling pane's phase and expects the current document ID and revision. Coordinates and sizes are in metres.

### Reshape a slab or railing

Use `live_get_element` to read the current geometry. Supply complete XY lists for the parts you want to replace. Each call, including any height or thickness change, takes one Undo.

- `live_update_slab` also accepts `boundary` and `holes`. List each polygon's corners once. Omit `holes` to keep the manual holes or pass `holes=[]` to clear them. For example, `holes=[[[1,1],[2,1],[2,2],[1,2]]]` replaces them with one square opening.
- Holes must fit inside the slab without touching or overlapping. Shaft cuts follow the model and only apply where the slab contains the shaft. Replace only straight boundaries. Slabs with custom layer edges cannot be reshaped.
- `live_update_railing` also accepts `path`, for example `[[0,0],[4,0],[4,3]]`. Preserve the point order and count on slopes so each point keeps its elevation. To close a path, repeat the first point at the end. A stair controls its own railing's path.

Limit edits to 1,000 points per railing path or slab outline including holes. Consecutive railing points must be at least 0.05 m apart.

### Compact reads

Start with `live_get_summary()` for the open document ID, path, revision, unsaved state and counts by kind. Counts include definitions, drawings and unsaved changes. Pass the ID and revision as `document_id` and `expected_revision` for the reads below. Use the same revision across pages.

- `live_get_properties` takes 1–200 `element_ids` and a list of `fields`. Each row contains the ID and just those fields, in input order. Choose `name`, `kind`, `mark` (explicit), `ifc_class`, `level_id`, `type_id`, `material_id` (direct assignment), or a measurement below. Openings follow their host's level. Unknown IDs or fields fail the request. Ask for fewer rows if the response exceeds 1 MiB.
- `live_aggregate` counts matches, optionally filtering by `kind`, `level_id` and `type_id`. Group by `kind`, `level_id`, `type_id` or `material_id` with `group_by`. For example, use `kind="Wall", field="length_m", group_by="level_id"` for total and average wall length per level. Missing group keys are null. Without grouping there is one row for all matches.
- `live_get_relationships` takes an `element_id` and returns its required direct `references`, a page of direct `dependents` and their total `dependent_count`. For example, an opening references its wall. Optional links such as finishes are excluded.

Groups and dependents accept `offset` (default 0) and `limit` (default 50, maximum 200). Totals cover all matches. For a numeric `field`, each group includes `sum`, `avg` and `value_count`. Null measurements are skipped. Without any values, both sum and average are null.

| Field | Applies to |
| --- | --- |
| `length_m` | Wall axis and beam length in plan |
| `height_m` | Walls, levels, openings, ceilings, railings, columns with fixed or constrained heights, stairs and rooms with explicit heights |
| `width_m` | Openings, beams and stairs |
| `depth_m` | Beams |
| `thickness_m` | Walls, slabs, roofs and ceilings |
| `elevation_m` | Levels |

## Test

```sh
tools/mcp/.venv/bin/python -m unittest discover -s tools/mcp -p 'test_*.py' -v
```

The protocol test launches the server with the official MCP client and uses `target/debug/creabim`, so run `cargo build --locked -p creabim-cli` first. It validates and builds `examples/small-house.json` in a temporary directory and checks read-only inspection and overwrite protection.
