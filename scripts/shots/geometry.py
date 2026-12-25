"""Procedural OBJ meshes for the render shots: no downloaded assets.

Every mesh is written as triangles, counter-clockwise seen from outside, in
metres. Supersolid and the Blender bridge then compute the same shading
normals from the same triangles.
"""
import math


def write_obj(path, vertices, triangles, comment):
    with open(path, "w") as f:
        f.write(f"# {comment}\n")
        for x, y, z in vertices:
            f.write(f"v {x:.6f} {y:.6f} {z:.6f}\n")
        for a, b, c in triangles:
            f.write(f"f {a + 1} {b + 1} {c + 1}\n")


def quad(triangles, a, b, c, d):
    triangles.append((a, b, c))
    triangles.append((a, c, d))


def sphere(path, segments=96, rings=48, radius=1.0):
    """A UV sphere centred on the origin, finer than the built-in 32 x 16
    one so glass and metal silhouettes stay round at 720p."""
    vertices = [(0.0, radius, 0.0)]
    for ring in range(1, rings):
        theta = math.pi * ring / rings
        for segment in range(segments):
            phi = 2.0 * math.pi * segment / segments
            vertices.append((radius * math.sin(theta) * math.cos(phi),
                             radius * math.cos(theta),
                             radius * math.sin(theta) * math.sin(phi)))
    vertices.append((0.0, -radius, 0.0))
    bottom = len(vertices) - 1

    def at(ring, segment):
        return 1 + (ring - 1) * segments + segment % segments

    triangles = []
    for segment in range(segments):
        triangles.append((0, at(1, segment + 1), at(1, segment)))
    for ring in range(1, rings - 1):
        for segment in range(segments):
            quad(triangles, at(ring, segment), at(ring, segment + 1),
                 at(ring + 1, segment + 1), at(ring + 1, segment))
    for segment in range(segments):
        triangles.append((bottom, at(rings - 1, segment), at(rings - 1, segment + 1)))
    write_obj(path, vertices, triangles, f"UV sphere, radius {radius}, {segments} x {rings}")


def sweep(path, width=16.0, front=6.0, back=3.0, radius=2.5, height=8.0, arc_segments=32):
    """A photo studio sweep: a floor from z = front to z = -back that bends
    up with `radius` into a back wall `height` tall. The floor top is y = 0."""
    profile = [(front, 0.0), (0.0, 0.0), (-back, 0.0)]
    for step in range(1, arc_segments + 1):
        t = 0.5 * math.pi * step / arc_segments
        profile.append((-back - radius * math.sin(t), radius - radius * math.cos(t)))
    profile.append((-back - radius, height))
    columns = 8
    vertices = []
    for z, y in profile:
        for column in range(columns + 1):
            vertices.append((-0.5 * width + width * column / columns, y, z))
    triangles = []
    for row in range(len(profile) - 1):
        for column in range(columns):
            a = row * (columns + 1) + column
            c = (row + 1) * (columns + 1) + column
            quad(triangles, a, a + 1, c + 1, c)
    write_obj(path, vertices, triangles,
              f"Studio sweep {width} m wide, {radius} m bend, {height} m wall")


def prism(path, side=0.6, length=1.6):
    """A triangular prism along X: an equilateral cross-section with its base
    on y = 0, flat faces split by the 45 degree crease."""
    h = side * math.sqrt(3.0) / 2.0
    section = [(0.0, -0.5 * side), (0.0, 0.5 * side), (h, 0.0)]  # (y, z)
    vertices = []
    for x in (-0.5 * length, 0.5 * length):
        for y, z in section:
            vertices.append((x, y, z))
    # Each side face gets its own vertices so normals never blend.
    triangles = [(0, 1, 2), (3, 5, 4)]
    for i in range(3):
        j = (i + 1) % 3
        base = len(vertices)
        vertices.extend([vertices[i], vertices[j], vertices[3 + j], vertices[3 + i]])
        quad(triangles, base, base + 3, base + 2, base + 1)
    write_obj(path, vertices, triangles, f"Equilateral prism, side {side} m, length {length} m")

