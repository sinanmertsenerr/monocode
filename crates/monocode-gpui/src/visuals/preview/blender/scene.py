"""Trusted Blender CLI entry point. Never interpolate a path or execute scene code."""
import os
import resource
import struct

import bpy
import numpy as np
from mathutils import Vector


def isolate():
    # Before decoding anything from the project, discard inherited handles,
    # cap the only writable file and fail closed if the sandbox isn't active.
    os.closerange(3, resource.getrlimit(resource.RLIMIT_NOFILE)[0])
    for key, value in (
        (resource.RLIMIT_CORE, 0),
        (resource.RLIMIT_FSIZE, 64 << 20),
        (resource.RLIMIT_NOFILE, 128),
        (resource.RLIMIT_CPU, 25),
    ):
        resource.setrlimit(key, (value, value))
    if bpy.app.online_access or bpy.context.preferences.filepaths.use_scripts_auto_execute:
        os._exit(20)
    try:
        os.stat("/usr/bin/sandbox-exec")
    except PermissionError:
        return
    os._exit(20)


TRI = np.dtype([("vertices", "<f4", (3, 4)), ("color", "u1", 4)])
LIGHT = np.array([0.36, -0.48, 0.80], dtype=np.float32)
MAX_TRIANGLES = 1_200_000


def color(material):
    if material is None:
        return (0.55, 0.61, 0.75)
    # Read a constant only. Do not run shader nodes, load images or render.
    tree = material.node_tree
    if tree:
        node = tree.nodes.get("Principled BSDF")
        if node and node.type == "BSDF_PRINCIPLED":
            socket = node.inputs.get("Base Color")
            if socket and not socket.is_linked:
                return socket.default_value[:3]
    return material.diffuse_color[:3]


def triangles(mesh, world, projection, budget):
    if len(mesh.vertices) > 400_000 or len(mesh.loops) > 600_000:
        os._exit(21)
    mesh.calc_loop_triangles()
    count = len(mesh.loop_triangles)
    if count == 0:
        return None
    if count > budget or len(mesh.materials) > 1024:
        os._exit(21)

    coords = np.empty((len(mesh.vertices), 3), np.float32)
    faces = np.empty((count, 3), np.int32)
    mesh.vertices.foreach_get("co", coords.ravel())
    mesh.loop_triangles.foreach_get("vertices", faces.ravel())
    points = coords @ world[:3, :3].T + world[:3, 3]
    records = np.empty(count, dtype=TRI)
    records["vertices"] = (points @ projection[:, :3].T + projection[:, 3])[faces]

    # Stable world-space studio light, including for scenes without lights.
    corners = points[faces]
    normal = np.cross(corners[:, 1] - corners[:, 0], corners[:, 2] - corners[:, 0])
    normal /= np.maximum(np.linalg.norm(normal, axis=1, keepdims=True), 1e-12)
    shade = 0.29 + 0.71 * np.maximum(0, normal @ LIGHT)
    colors = np.array([color(m) for m in mesh.materials] or [color(None)], np.float32)
    slots = np.zeros(count, np.int32)
    if len(colors) > 1:
        mesh.loop_triangles.foreach_get("material_index", slots)
        np.clip(slots, 0, len(colors) - 1, out=slots)
    rgb = np.clip(colors[slots] * shade[:, None], 0, 1)
    records["color"][:, :3] = np.rint(255 * rgb ** (1 / 2.2))
    records["color"][:, 3] = 255
    return records


def sample(scene, number, auto, bounds, budget):
    scene.frame_set(number)
    graph = bpy.context.evaluated_depsgraph_get()
    if auto:
        view = Vector((-4, 9, -4)).to_track_quat("-Z", "Y").inverted().to_matrix().to_4x4()
        projection = np.array(view, np.float32)
        projection[2] *= -1
    else:
        camera = scene.camera.evaluated_get(graph)
        render = scene.render
        lens = camera.calc_matrix_camera(
            graph, x=render.resolution_x, y=render.resolution_y,
            scale_x=render.pixel_aspect_x, scale_y=render.pixel_aspect_y,
        )
        projection = np.array(lens @ camera.matrix_world.normalized().inverted(), np.float32)

    parts = []
    for i, instance in enumerate(graph.object_instances):
        if i >= 4096:
            os._exit(21)
        obj = instance.object
        if not instance.show_self or obj.hide_render:
            continue
        if obj.type not in {"MESH", "CURVE", "SURFACE", "FONT", "META"}:
            continue
        # The graph already contains evaluated meshes (shape keys, rigs,
        # modifiers and instances). Temporary conversions belong to Blender.
        convert = obj.type != "MESH"
        mesh = obj.to_mesh() if convert else obj.data
        try:
            world = np.array(instance.matrix_world, np.float32)
            data = triangles(mesh, world, projection, budget)
        finally:
            if convert:
                obj.to_mesh_clear()
        if data is None:
            continue
        if auto:
            points = data["vertices"][:, :, :3]
            bounds[0] = np.minimum(bounds[0], points.min(axis=(0, 1)))
            bounds[1] = np.maximum(bounds[1], points.max(axis=(0, 1)))
        parts.append(data)
        budget -= len(data)
    return parts


def main():
    isolate()
    result = bpy.ops.wm.open_mainfile(
        filepath=os.path.abspath("input.blend"), load_ui=False, use_scripts=False
    )
    if "FINISHED" not in result:
        os._exit(22)
    if bpy.data.libraries:
        os._exit(23)
    scene = bpy.context.scene
    first = scene.frame_start
    span = scene.frame_end - first + 1
    if span < 2:
        os._exit(24)
    render = scene.render
    duration = round(1_000_000_000 * span * render.fps_base / render.fps)
    aspect = render.resolution_x * render.pixel_aspect_x / (render.resolution_y * render.pixel_aspect_y)
    auto = not scene.camera
    bounds = np.array([[np.inf] * 3, [-np.inf] * 3])
    remaining = MAX_TRIANGLES
    parts = sample(scene, first, auto, bounds, 200_000)
    size = sum(map(len, parts))
    count = min(span, 60, remaining // max(1, size))
    with open("triangles", "r+b") as out:
        out.write(struct.pack("<4sBB38x", b"WORK", 0, count))
        out.flush()
        for i in range(count):
            if i:
                number = first + round(i * (span - 1) / (count - 1))
                parts = sample(scene, number, auto, bounds, min(remaining, 200_000))
            size = sum(map(len, parts))
            remaining -= size
            out.write(struct.pack("<I", size))
            for part in parts:
                out.write(part)
            parts.clear()
            out.flush()
            os.pwrite(out.fileno(), bytes([i + 1]), 4)
        if remaining == MAX_TRIANGLES:
            os._exit(25)
        # One fit for the entire timeline. Per-frame centering would hide
        # a translating object, and camera animation must retain its framing.
        center, scale = (0, 0, 0), (1, 1, 1)
        if auto:
            center = bounds.mean(axis=0)
            x, y, z = bounds[1] - bounds[0]
            fit = 1.8 / max(x / aspect, y, 1e-9)
            scale = (fit / aspect, fit, 1.9 / max(z, 1e-9))
        out.seek(0)
        out.write(struct.pack("<4sIQ7f", b"MCB1", count, duration, aspect, *center, *scale))


main()
