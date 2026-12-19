"""Local MCP access to saved CreaBIM projects and the CreaBIM CLI."""

import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
from typing import Any

from mcp.server.fastmcp import FastMCP
from mcp.types import ToolAnnotations

import project

mcp = FastMCP('CreaBIM')
READ_ONLY = ToolAnnotations(readOnlyHint=True, destructiveHint=False, openWorldHint=False)
CREATE = ToolAnnotations(readOnlyHint=False, destructiveHint=False, openWorldHint=False)
DESTRUCTIVE = ToolAnnotations(readOnlyHint=False, destructiveHint=True, openWorldHint=False)


def run_cli(*args: str) -> tuple[str, str]:
    root = Path(__file__).resolve().parents[2]
    configured = os.environ.get('CREABIM_CLI')
    binary = 'creabim.exe' if os.name == 'nt' else 'creabim'
    candidates = [configured] if configured else [
        shutil.which(binary), root / 'target' / 'release' / binary,
        root / 'target' / 'debug' / binary,
    ]
    executable = next((str(p) for p in candidates if p and Path(p).is_file()), None)
    if executable is None:
        raise RuntimeError('CreaBIM CLI not found. Set CREABIM_CLI to the executable path.')
    try:
        result = subprocess.run([executable, *args], capture_output=True, text=True,
                                timeout=120, check=False)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise RuntimeError(f'Could not run CreaBIM CLI: {e}') from e
    if result.returncode:
        raise ValueError((result.stderr or result.stdout or 'CreaBIM command failed').strip())
    return result.stdout.strip(), result.stderr.strip()


@mcp.tool(annotations=READ_ONLY, structured_output=True)
def inspect_project(project_path: str) -> dict[str, Any]:
    """Read metadata and element count from a saved .creabim project."""
    return project.inspect_project(project_path)


@mcp.tool(annotations=READ_ONLY, structured_output=True)
def list_elements(project_path: str, kind: str | None = None, offset: int = 0,
                  limit: int = 50, search: str | None = None) -> dict[str, Any]:
    """List saved elements by optional exact kind and name search, in pages of up to 200."""
    return project.list_elements(project_path, kind, offset, limit, search)


@mcp.tool(annotations=READ_ONLY, structured_output=True)
def get_element(project_path: str, element_id: str) -> dict[str, Any]:
    """Get all stored properties of one element by its ID."""
    return project.get_element(project_path, element_id)


@mcp.tool(annotations=READ_ONLY, structured_output=True)
def get_schema() -> dict[str, Any]:
    """Return the JSON schema for CreaBIM model specifications."""
    return json.loads(run_cli('json-schema')[0])


@mcp.tool(annotations=READ_ONLY, structured_output=True)
def check_spec(spec_path: str) -> dict[str, Any]:
    """Check a model specification JSON file without saving a project."""
    output, warnings = run_cli('build', '--check', str(Path(spec_path).expanduser().absolute()))
    return {'valid': True, 'report': output, 'warnings': warnings}


@mcp.tool(annotations=CREATE, structured_output=True)
def build_project(spec_path: str, output_path: str) -> dict[str, Any]:
    """Build a new .creabim project from a spec. Existing files are never replaced."""
    spec = Path(spec_path).expanduser().absolute()
    output = Path(output_path).expanduser().absolute()
    if output.suffix.lower() != '.creabim':
        raise ValueError('Output must have the .creabim extension')

    def check_destination():
        for path in (output, *(Path(str(output) + suffix) for suffix in ('-wal', '-shm', '-journal'))):
            if os.path.lexists(path):
                raise FileExistsError(f'Output or SQLite sidecar already exists: {path}')

    check_destination()
    if not output.parent.is_dir():
        raise ValueError(f'Output directory does not exist: {output.parent}')
    with tempfile.TemporaryDirectory(prefix='.creabim-mcp-', dir=output.parent) as tmp:
        candidate = Path(tmp) / output.name
        report, warnings = run_cli('build', str(spec), str(candidate))
        check_destination()
        # Linking on the same filesystem makes no-overwrite atomic.
        os.link(candidate, output)
    return {'path': str(output), 'report': report, 'warnings': warnings}


def _supplied(**fields: Any) -> dict[str, Any]:
    return {key: value for key, value in fields.items() if value is not None}


def _opening(wall_id: str, center: float | None, opening_type_id: str | None,
             name: str | None, offset: float | None, width: float | None,
             height: float | None, sill: float | None) -> dict[str, Any]:
    typed = _supplied(center=center, opening_type_id=opening_type_id)
    sized = _supplied(name=name, offset=offset, width=width, height=height, sill=sill)
    if (len(typed) == 2 and not sized) or (len(sized) == 5 and not typed):
        return {'wall_id': wall_id, **typed, **sized}
    raise ValueError('Provide center and opening_type_id, or name, offset, width, height and sill')


if os.environ.get('CREABIM_MCP_PORT') and os.environ.get('CREABIM_MCP_TOKEN'):
    def live_call(command: str, args: dict[str, Any], document_id: str | None = None,
                  expected_revision: int | None = None) -> dict[str, Any]:
        token = os.environ['CREABIM_MCP_TOKEN']
        try:
            port = int(os.environ['CREABIM_MCP_PORT'])
            if not 1 <= port <= 65535 or len(token) < 32:
                raise ValueError
        except ValueError:
            raise RuntimeError('Live bridge requires a valid port and a token of at least 32 characters') from None
        request = {'token': token, 'command': command, 'args': args}
        if document_id is not None:
            request['document_id'] = document_id
        if expected_revision is not None:
            request['expected_revision'] = expected_revision
        payload = (json.dumps(request, ensure_ascii=False, allow_nan=False) + '\n').encode('utf-8')
        if len(payload) > 1024 * 1024:
            raise ValueError('Live bridge request exceeds 1 MiB')
        try:
            with socket.create_connection(('127.0.0.1', port), timeout=30) as conn:
                conn.sendall(payload)
                with conn.makefile('rb') as stream:
                    raw = stream.readline(1024 * 1024 + 1)
        except OSError:
            raise RuntimeError('Live bridge connection failed or timed out; inspect the document before retrying') from None
        if not raw.endswith(b'\n') or len(raw) > 1024 * 1024:
            raise RuntimeError('Incomplete or oversized live bridge response; inspect the document before retrying')
        try:
            response = json.loads(raw)
        except (UnicodeDecodeError, json.JSONDecodeError):
            raise RuntimeError('Invalid live bridge response; inspect the document before retrying') from None
        if not isinstance(response, dict) or type(response.get('ok')) is not bool:
            raise RuntimeError('Invalid live bridge response; inspect the document before retrying')
        if not response['ok']:
            raise RuntimeError(str(response.get('error', 'Live bridge rejected the command')).replace(token, '[redacted]'))
        if not isinstance(response.get('result'), dict):
            raise RuntimeError('Invalid live bridge result; inspect the document before retrying')
        return response['result']

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_get_context() -> dict[str, Any]:
        """Read the focused pane, view, level, phase, selection count and unsaved state.

        Pass document_id and the returned revision (as expected_revision) to live queries.
        """
        return live_call('get_context', {})

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_get_selection(document_id: str, expected_revision: int,
                           offset: int | None = None, limit: int | None = None) -> dict[str, Any]:
        """List the current selection and active element ID. Pages default to 50, maximum 200.

        Selection may change without a model edit. Use the returned IDs for live_get_elements.
        """
        return live_call('get_selection', _supplied(offset=offset, limit=limit),
                         document_id, expected_revision)

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_query_elements(document_id: str, expected_revision: int, kind: str | None = None,
                            search: str | None = None, level_id: str | None = None,
                            type_id: str | None = None, material_id: str | None = None,
                            bounds: list[list[float]] | None = None, near: list[float] | None = None,
                            radius: float | None = None, offset: int | None = None,
                            limit: int | None = None) -> dict[str, Any]:
        """Find elements by exact kind, name substring, level, type, material or location.

        Filters combine. Spatial filters test the native rotation point in metres.
        Use bounds=[minXYZ, maxXYZ] or near=[x,y,z] with radius. Pages default to 50, max 200.
        """
        args = _supplied(kind=kind, search=search, level_id=level_id, type_id=type_id,
                         material_id=material_id, bounds=bounds, near=near, radius=radius,
                         offset=offset, limit=limit)
        return live_call('query_elements', args, document_id, expected_revision)

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_get_elements(document_id: str, expected_revision: int,
                          element_ids: list[str]) -> dict[str, Any]:
        """Read 1 to 200 complete elements in request order at one revision. All IDs must exist."""
        return live_call('get_elements', {'element_ids': element_ids}, document_id, expected_revision)

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_get_element(document_id: str, element_id: str) -> dict[str, Any]:
        """Read an element from the open document by UUID. Find IDs with live_inspect."""
        return live_call('get_element', {'element_id': element_id}, document_id)

    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_move_element(document_id: str, expected_revision: int, element_id: str,
                          delta: list[float]) -> dict[str, Any]:
        """Move a wall, slab, column or beam by an XYZ displacement in metres."""
        return live_call('move_element', {'element_id': element_id, 'delta': delta},
                         document_id, expected_revision)

    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_delete_element(document_id: str, expected_revision: int,
                            element_id: str) -> dict[str, Any]:
        """Delete a wall, opening, column or beam with no dependents (deleted_id).
        Earlier phases and other options keep it when only taken down (taken_down_id).
        """
        return live_call('delete_element', {'element_id': element_id},
                         document_id, expected_revision)

    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_undo(document_id: str, expected_revision: int) -> dict[str, Any]:
        """Undo the most recent edit to the open document, including edits made in the app."""
        return live_call('undo', {}, document_id, expected_revision)

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_inspect(offset: int | None = None, limit: int | None = None,
                     kind: str | None = None) -> dict[str, Any]:
        """Inspect the open document, levels, wall types and a page of element IDs."""
        args = {key: value for key, value in {'offset': offset, 'limit': limit, 'kind': kind}.items()
                if value is not None}
        return live_call('inspect_document', args)

    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_level(document_id: str, expected_revision: int, name: str,
                          elevation: float, height: float) -> dict[str, Any]:
        """Create a level and its plan in the open document, with dimensions in metres."""
        args = {'name': name, 'elevation': elevation, 'height': height}
        return live_call('create_level', args, document_id, expected_revision)

    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_column(document_id: str, expected_revision: int, level_id: str,
                           name: str, position: list[float], width: float,
                           depth: float, height: float) -> dict[str, Any]:
        """Create a rectangular column on a level, with XY position and dimensions in metres."""
        args = {'level_id': level_id, 'name': name, 'position': position,
                'width': width, 'depth': depth, 'height': height}
        return live_call('create_column', args, document_id, expected_revision)

    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_beam(document_id: str, expected_revision: int, level_id: str,
                         name: str, start: list[float], end: list[float],
                         width: float, depth: float, top_offset: float = 0) -> dict[str, Any]:
        """Create a rectangular beam on a level, with XY endpoints and dimensions in metres."""
        args = {'level_id': level_id, 'name': name, 'start': start, 'end': end,
                'width': width, 'depth': depth, 'top_offset': top_offset}
        return live_call('create_beam', args, document_id, expected_revision)

    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_wall(document_id: str, expected_revision: int, level_id: str,
                         start: list[float], end: list[float], wall_type_id: str | None = None,
                         thickness: float | None = None, location: str | None = None) -> dict[str, Any]:
        """Create a wall in the open document. Coordinates and thickness are in metres.

        Inspect first for the document ID, revision, level IDs and wall type IDs. A wall
        type uses its defaults and cannot be combined with thickness or location.
        An untyped wall defaults to 0.20 m thickness and Centre location.
        """
        if wall_type_id is not None and (thickness is not None or location is not None):
            raise ValueError('A wall type cannot be combined with thickness or location overrides')
        args = {'level_id': level_id, 'start': start, 'end': end}
        args.update({k: v for k, v in {'wall_type_id': wall_type_id, 'thickness': thickness,
                                       'location': location}.items() if v is not None})
        return live_call('create_wall', args, document_id, expected_revision)

    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_update_wall(document_id: str, expected_revision: int, element_id: str,
                         start: list[float] | None = None, end: list[float] | None = None,
                         height: float | None = None, base_offset: float | None = None,
                         thickness: float | None = None) -> dict[str, Any]:
        """Edit a straight wall in metres. Use XY endpoints on its location line.

        Joined walls can follow. Base offset is relative to the level. Height preserves
        a top level constraint. Layered walls keep their assembly thickness.
        """
        args = _supplied(element_id=element_id, start=start, end=end, height=height,
                         base_offset=base_offset, thickness=thickness)
        return live_call('update_wall', args, document_id, expected_revision)

    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_update_opening(document_id: str, expected_revision: int, element_id: str,
                            offset: float | None = None, center: float | None = None,
                            width: float | None = None, height: float | None = None,
                            sill: float | None = None) -> dict[str, Any]:
        """Resize or move a bare wall opening (Hole) in metres. Doors and windows have their own tools.

        Measure offset to the near edge or center to the midpoint from the wall start.
        Sill is measured above the wall base.
        """
        args = _supplied(element_id=element_id, offset=offset, center=center,
                         width=width, height=height, sill=sill)
        return live_call('update_opening', args, document_id, expected_revision)


    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_door(document_id: str, expected_revision: int, wall_id: str,
                         center: float | None = None, opening_type_id: str | None = None,
                         name: str | None = None, offset: float | None = None,
                         width: float | None = None, height: float | None = None,
                         sill: float | None = None) -> dict[str, Any]:
        """Place a door on a wall UUID. Use a type and center, or explicit dimensions.

        Measure center from the wall start. For explicit dimensions, pass name, offset
        (from the wall start to the opening's near edge), width, height and sill. Units: metres.
        """
        args = _opening(wall_id, center, opening_type_id, name, offset, width, height, sill)
        return live_call('create_door', args, document_id, expected_revision)


    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_update_door(document_id: str, expected_revision: int, element_id: str,
                         material_id: str | None = None,
                         clear_material: bool = False, frame_width: float | None = None,
                         frame_depth: float | None = None, flip_hand: bool | None = None,
                         flip_facing: bool | None = None, offset: float | None = None,
                         center: float | None = None, width: float | None = None,
                         height: float | None = None, sill: float | None = None) -> dict[str, Any]:
        """Edit a door's position, size, material, frame, hinge and swing in place.

        In metres, measure offset to the near edge or center to the midpoint from the
        wall start. Sill is measured above the wall base.
        Set flip_hand to hinge at the end jamb and flip_facing to swing to the exterior.
        Both are states. Use clear_material to remove the assigned material.
        """
        args = _supplied(element_id=element_id, material_id=material_id,
                         clear_material=clear_material or None, frame_width=frame_width,
                         frame_depth=frame_depth, flip_hand=flip_hand, flip_facing=flip_facing,
                         offset=offset, center=center, width=width, height=height, sill=sill)
        return live_call('update_door', args, document_id, expected_revision)


    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_window(document_id: str, expected_revision: int, wall_id: str,
                           center: float | None = None, opening_type_id: str | None = None,
                           name: str | None = None, offset: float | None = None,
                           width: float | None = None, height: float | None = None,
                           sill: float | None = None) -> dict[str, Any]:
        """Place a window on a wall UUID. Use a type and center, or explicit dimensions.

        Measure center from the wall start. For explicit dimensions, pass name, offset
        (from the wall start to the opening's near edge), width, height and sill. Units: metres.
        """
        args = _opening(wall_id, center, opening_type_id, name, offset, width, height, sill)
        return live_call('create_window', args, document_id, expected_revision)


    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_update_window(document_id: str, expected_revision: int, element_id: str,
                           material_id: str | None = None, clear_material: bool = False,
                           frame_width: float | None = None, frame_depth: float | None = None,
                           panes_across: int | None = None, panes_up: int | None = None,
                           flip_facing: bool | None = None, offset: float | None = None,
                           center: float | None = None, width: float | None = None,
                           height: float | None = None, sill: float | None = None) -> dict[str, Any]:
        """Edit a window's position, size, material, frame, pane grid and orientation.

        For wall windows, measure offset to the near edge or center to the midpoint from
        the wall start. Sill is measured above the wall base. All lengths are in metres.
        Use 1 to 12 panes per direction.
        Set flip_facing to true for inside or false for outside.
        """
        args = _supplied(element_id=element_id, material_id=material_id,
                         clear_material=clear_material or None, frame_width=frame_width,
                         frame_depth=frame_depth, panes_across=panes_across, panes_up=panes_up,
                         flip_facing=flip_facing, offset=offset, center=center,
                         width=width, height=height, sill=sill)
        return live_call('update_window', args, document_id, expected_revision)


    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_measure_room(document_id: str, expected_revision: int, element_id: str | None = None,
                          level_id: str | None = None, at: list[float] | None = None) -> dict[str, Any]:
        """Measure a room by ID or preview the enclosure around an XY point (level_id and at).
        Returns net and gross areas in m², perimeter and height in m, outline and bounding IDs.
        An open enclosure has null areas and perimeter. No model changes.
        """
        return live_call('measure_room', _supplied(element_id=element_id, level_id=level_id, at=at),
                         document_id, expected_revision)


    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_room(document_id: str, expected_revision: int, level_id: str,
                         at: list[float] | None = None, boundary: list[list[float]] | None = None,
                         name: str | None = None, number: str | None = None, height: float | None = None,
                         floor_finish: str | None = None, wall_finish: str | None = None,
                         ceiling_finish: str | None = None, occupancy: str | None = None,
                         department: str | None = None) -> dict[str, Any]:
        """Create a room and plan tags. Give at=[x,y] to follow walls and room separators or a
        fixed boundary of 3–1000 XY corners without repeating the first. Units are metres.
        Omit number for the next on this level and height to follow the ceiling or storey.
        """
        args = _supplied(level_id=level_id, at=at, boundary=boundary, name=name, number=number,
                         height=height, floor_finish=floor_finish, wall_finish=wall_finish,
                         ceiling_finish=ceiling_finish, occupancy=occupancy, department=department)
        return live_call('create_room', args, document_id, expected_revision)


    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_update_room(document_id: str, expected_revision: int, element_id: str,
                         at: list[float] | None = None, boundary: list[list[float]] | None = None,
                         name: str | None = None, number: str | None = None, height: float | None = None,
                         auto_height: bool | None = None, floor_finish: str | None = None,
                         wall_finish: str | None = None, ceiling_finish: str | None = None,
                         occupancy: str | None = None, department: str | None = None) -> dict[str, Any]:
        """Edit a room in place. Give at=[x,y] to follow walls or boundary to redraw it (metres).
        Omit both to keep the shape. Use auto_height=true to clear a fixed height.
        Empty strings clear finishes, occupancy or department. Measure again after editing.
        """
        args = _supplied(element_id=element_id, at=at, boundary=boundary, name=name, number=number,
                         height=height, auto_height=auto_height, floor_finish=floor_finish,
                         wall_finish=wall_finish, ceiling_finish=ceiling_finish,
                         occupancy=occupancy, department=department)
        return live_call('update_room', args, document_id, expected_revision)


    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_slab(document_id: str, expected_revision: int, level_id: str,
                         boundary: list[list[float]], name: str | None = None,
                         thickness: float | None = None) -> dict[str, Any]:
        """Create a straight-edged slab on a level UUID. XY points and thickness are in metres."""
        args = _supplied(level_id=level_id, boundary=boundary, name=name, thickness=thickness)
        return live_call('create_slab', args, document_id, expected_revision)


    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_update_slab(document_id: str, expected_revision: int, element_id: str,
                         thickness: float | None = None,
                         top_offset: float | None = None,
                         boundary: list[list[float]] | None = None,
                         holes: list[list[list[float]]] | None = None) -> dict[str, Any]:
        """Edit a slab in metres. The top stays put unless top_offset is supplied.

        Supply the complete straight boundary or list of holes as XY polygons without
        repeating the first point. Omit holes to keep them or pass [] to clear manual holes.
        """
        args = _supplied(element_id=element_id, thickness=thickness, top_offset=top_offset,
                         boundary=boundary, holes=holes)
        return live_call('update_slab', args, document_id, expected_revision)


    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_stair(document_id: str, expected_revision: int, level_id: str,
                          start: list[float], toward: list[float]) -> dict[str, Any]:
        """Create a straight stair with the native defaults. XY points are in metres.

        The second point sets the direction of travel. The stair rises to the
        next level, or by the current level's height if it is the top level.
        """
        return live_call('create_stair', {'level_id': level_id, 'start': start, 'toward': toward},
                         document_id, expected_revision)


    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_update_stair(document_id: str, expected_revision: int, element_id: str,
                          width: float) -> dict[str, Any]:
        """Set the width of a straight stair in metres."""
        return live_call('update_stair', {'element_id': element_id, 'width': width},
                         document_id, expected_revision)


    @mcp.tool(annotations=CREATE, structured_output=True)
    def live_create_railing(document_id: str, expected_revision: int, level_id: str,
                            path: list[list[float]]) -> dict[str, Any]:
        """Create a free-standing railing along an XY path on a level. Units are metres."""
        return live_call('create_railing', {'level_id': level_id, 'path': path},
                         document_id, expected_revision)


    @mcp.tool(annotations=DESTRUCTIVE, structured_output=True)
    def live_update_railing(document_id: str, expected_revision: int, element_id: str,
                            height: float | None = None,
                            path: list[list[float]] | None = None) -> dict[str, Any]:
        """Edit height or replace a free-standing railing's XY path in metres.

        Point elevations are preserved. Keep the same point count on sloping paths.
        A railing following a stair accepts only height.
        """
        args = _supplied(element_id=element_id, height=height, path=path)
        return live_call('update_railing', args, document_id, expected_revision)


    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_get_summary() -> dict[str, Any]:
        """Get the open document ID, path, revision, unsaved state and counts by kind."""
        return live_call('get_summary', {})

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_get_properties(document_id: str, expected_revision: int, element_ids: list[str],
                            fields: list[str]) -> dict[str, Any]:
        """Read selected fields for 1–200 IDs. Inapplicable fields are null.

        Fields are name, kind, mark, ifc_class, level_id, type_id, material_id (direct),
        length_m, height_m, width_m, thickness_m, depth_m and elevation_m.
        Automatic storey or ceiling heights for columns, stairs and rooms are null.
        """
        return live_call('get_properties', {'element_ids': element_ids, 'fields': fields},
                         document_id, expected_revision)

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_get_relationships(document_id: str, expected_revision: int, element_id: str,
                               offset: int | None = None, limit: int | None = None) -> dict[str, Any]:
        """List direct references and a page of direct dependents (up to 200 IDs)."""
        return live_call('get_relationships', _supplied(element_id=element_id, offset=offset, limit=limit),
                         document_id, expected_revision)

    @mcp.tool(annotations=READ_ONLY, structured_output=True)
    def live_aggregate(document_id: str, expected_revision: int, kind: str | None = None,
                       level_id: str | None = None, type_id: str | None = None,
                       field: str | None = None, group_by: str | None = None,
                       offset: int | None = None, limit: int | None = None) -> dict[str, Any]:
        """Count matches, optionally grouped by kind, level_id, type_id or direct material_id.

        For sum and average pass length_m, height_m, width_m, thickness_m, depth_m or
        elevation_m as field. Average uses value_count, skipping nulls including automatic
        storey or ceiling heights for columns, stairs and rooms. Pages hold up to 200 groups.
        """
        args = _supplied(kind=kind, level_id=level_id, type_id=type_id, field=field,
                         group_by=group_by, offset=offset, limit=limit)
        return live_call('aggregate', args, document_id, expected_revision)


if __name__ == '__main__':
    mcp.run(transport='stdio')
