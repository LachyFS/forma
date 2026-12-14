# `mallow blender --post` hook for S06: Cycles node versions of the three
# custom WGSL surfaces (docs/shots/S06-*.wgsl). Runs inside the generated
# script with `bpy` in scope.
#
# * Checker: exact. Blender's Checker Texture on Object coordinates is the
#   formula the WGSL body reproduces.
# * Wood: exact. The rings are plain math, rebuilt node for node.
# * Marble: the same value noise, turbulence and veins, rebuilt node for
#   node in world space. Its hash is fract(sin(x) * 43758.5453), so where
#   the two GPUs' sin() differ in the last bits a cell's value differs; the
#   veins' frequency, width and waviness are the same.
#
# Meshmallow applies OpenPBR coat darkening (base * (1 - k) / (1 - k base))
# and meets the coat with the base's relative IOR; both are applied here
# because Cycles' coat does neither.

COAT_ETA = 1.5
F_AVG = (COAT_ETA - 1.0) / (4.08567 + 1.00071 * COAT_ETA)
K = 1.0 - (1.0 - F_AVG) / (COAT_ETA * COAT_ETA)


class Graph:
    def __init__(self, material):
        self.tree = material.node_tree
        self.nodes, self.links = self.tree.nodes, self.tree.links
        self.bsdf = next(n for n in self.nodes if n.type == "BSDF_PRINCIPLED")

    def node(self, kind, **props):
        n = self.nodes.new(kind)
        for key, value in props.items():
            setattr(n, key, value)
        return n

    def feed(self, socket, value):
        if isinstance(value, (int, float)):
            socket.default_value = value
        elif isinstance(value, (tuple, list)):
            socket.default_value = list(value)[: len(socket.default_value)]
        else:
            self.links.new(value, socket)

    def math(self, op, a, b=0.0):
        n = self.node("ShaderNodeMath", operation=op)
        self.feed(n.inputs[0], a)
        self.feed(n.inputs[1], b)
        return n.outputs[0]

    def vec(self, op, a, b=(0.0, 0.0, 0.0)):
        n = self.node("ShaderNodeVectorMath", operation=op)
        self.feed(n.inputs[0], a)
        self.feed(n.inputs[1], b)
        return n.outputs["Value" if op in ("DOT_PRODUCT", "LENGTH") else "Vector"]

    def scale(self, a, s):
        n = self.node("ShaderNodeVectorMath", operation="SCALE")
        self.feed(n.inputs[0], a)
        self.feed(n.inputs["Scale"], s)
        return n.outputs["Vector"]

    def xyz(self, vector):
        n = self.node("ShaderNodeSeparateXYZ")
        self.feed(n.inputs[0], vector)
        return n.outputs[0], n.outputs[1], n.outputs[2]

    def combine(self, x, y, z):
        n = self.node("ShaderNodeCombineXYZ")
        for socket, value in zip(n.inputs, (x, y, z)):
            self.feed(socket, value)
        return n.outputs[0]

    def mix_color(self, a, b, t):
        n = self.node("ShaderNodeMix", data_type="RGBA", blend_type="MIX")
        self.feed(n.inputs["Factor"], t)
        self.feed(n.inputs[6], a)
        self.feed(n.inputs[7], b)
        return n.outputs[2]

    def mix_float(self, a, b, t):
        return self.math("ADD", a, self.math("MULTIPLY", self.math("SUBTRACT", b, a), t))

    def smoothstep(self, lo, hi, x):
        n = self.node("ShaderNodeMapRange", interpolation_type="SMOOTHSTEP", clamp=True)
        self.feed(n.inputs["Value"], x)
        n.inputs["From Min"].default_value = lo
        n.inputs["From Max"].default_value = hi
        return n.outputs["Result"]

    def coords(self, name):
        return self.node("ShaderNodeTexCoord").outputs[name]

    def darken(self, color, amount):
        """OpenPBR coat darkening of a base color, scaled by `amount`."""
        darkened = self.vec("DIVIDE", self.scale(color, 1.0 - K),
                            self.vec("SUBTRACT", (1.0, 1.0, 1.0), self.scale(color, K)))
        return self.mix_color(color, darkened, amount)

    def surface(self, color=None, roughness=None, **inputs):
        if color is not None:
            self.feed(self.bsdf.inputs["Base Color"], color)
        if roughness is not None:
            self.feed(self.bsdf.inputs["Roughness"], roughness)
        for name, value in inputs.items():
            self.feed(self.bsdf.inputs[name.replace("_", " ")], value)


def material(object_name):
    return bpy.data.objects[object_name].active_material


def checker():
    g = Graph(material("Checker ball"))
    tex = g.node("ShaderNodeTexChecker")
    g.links.new(g.coords("Object"), tex.inputs["Vector"])
    tex.inputs["Scale"].default_value = 4.0
    tex.inputs["Color1"].default_value = (0.85, 0.82, 0.75, 1.0)
    tex.inputs["Color2"].default_value = (0.04, 0.045, 0.05, 1.0)
    g.surface(color=tex.outputs["Color"], roughness=g.mix_float(0.6, 0.25, tex.outputs["Fac"]))


def wood():
    g = Graph(material("Wood ball"))
    gx, gy, gz = g.xyz(g.coords("Generated"))
    # Meshmallow's generated (x, y, z) is Blender's (x, z, 1 - y).
    cx = g.math("MULTIPLY", g.math("SUBTRACT", gx, 0.5), 0.8)
    cy = g.math("MULTIPLY", g.math("SUBTRACT", gz, 0.5), 0.8)
    cz = g.math("MULTIPLY", g.math("SUBTRACT", 0.5, gy), 0.8)
    ax = g.math("SUBTRACT", cx, 0.12)
    ay = g.math("ADD", cz, 0.08)
    r = g.vec("LENGTH", g.combine(ax, ay, 0.0))
    angle = g.math("ARCTAN2", ay, ax)
    wobble = g.math("ADD",
                    g.math("MULTIPLY", 0.03, g.math("SINE", g.math(
                        "ADD", g.math("MULTIPLY", cy, 9.0), g.math("MULTIPLY", angle, 3.0)))),
                    g.math("MULTIPLY", 0.02, g.math("SINE", g.math("MULTIPLY", cy, 23.0))))
    rings = g.math("FRACT", g.math("MULTIPLY", g.math("ADD", r, wobble), 18.0))
    band = g.math("MULTIPLY", g.smoothstep(0.0, 0.35, rings),
                  g.math("SUBTRACT", 1.0, g.smoothstep(0.6, 1.0, rings)))
    grain = g.math("ADD", 0.5, g.math("MULTIPLY", 0.5, g.math("SINE", g.math(
        "ADD", g.math("MULTIPLY", cy, 220.0), g.math("MULTIPLY", r, 40.0)))))
    color = g.mix_color((0.30, 0.14, 0.05, 1.0), (0.62, 0.38, 0.17, 1.0), band)
    color = g.scale(color, g.math("ADD", 0.9, g.math("MULTIPLY", 0.1, grain)))
    coat = 0.6
    g.surface(color=g.darken(color, coat), roughness=g.mix_float(0.55, 0.38, band),
              Coat_Weight=coat, Coat_Roughness=0.12, Coat_IOR=COAT_ETA,
              IOR=1.5 + (1.0 - 1.5) * coat)


def value_noise(g, q):
    """The WGSL body's trilinear value noise at q, in [0, 1]."""
    cell = g.vec("FLOOR", q)
    f = g.vec("FRACTION", q)
    w = g.vec("MULTIPLY", g.vec("MULTIPLY", f, f),
              g.vec("SUBTRACT", (3.0, 3.0, 3.0), g.scale(f, 2.0)))
    high = g.xyz(w)
    low = [g.math("SUBTRACT", 1.0, c) for c in high]
    n = None
    for corner in range(8):
        o = (corner & 1, (corner >> 1) & 1, (corner >> 2) & 1)
        d = g.vec("DOT_PRODUCT", g.vec("ADD", cell, [float(c) for c in o]), (127.1, 311.7, 74.7))
        h = g.math("FRACT", g.math("MULTIPLY", g.math("SINE", d), 43758.5453))
        k = [high[i] if o[i] else low[i] for i in range(3)]
        term = g.math("MULTIPLY", g.math("MULTIPLY", g.math("MULTIPLY", h, k[0]), k[1]), k[2])
        n = term if n is None else g.math("ADD", n, term)
    return n


def marble():
    g = Graph(material("Marble ball"))
    # World position in Meshmallow axes: Blender (x, y, z) is Meshmallow
    # (x, -z, y).
    bx, by, bz = g.xyz(g.node("ShaderNodeNewGeometry").outputs["Position"])
    p = g.scale(g.combine(bx, bz, g.math("MULTIPLY", by, -1.0)), 2.5)
    turbulence = None
    q = p
    amplitude = 0.5
    for _ in range(5):
        n = value_noise(g, q)
        term = g.math("MULTIPLY", g.math("ABSOLUTE", g.math(
            "SUBTRACT", g.math("MULTIPLY", n, 2.0), 1.0)), amplitude)
        turbulence = term if turbulence is None else g.math("ADD", turbulence, term)
        amplitude *= 0.5
        q = g.scale(q, 2.03)
    along = g.vec("DOT_PRODUCT", p, (0.8, 0.5, 0.3))
    veins = g.math("ADD", 0.5, g.math("MULTIPLY", 0.5, g.math("SINE", g.math(
        "ADD", g.math("MULTIPLY", along, 3.0), g.math("MULTIPLY", turbulence, 7.0)))))
    v = g.math("POWER", veins, 0.4)
    color = g.mix_color((0.20, 0.21, 0.24, 1.0), (0.90, 0.88, 0.84, 1.0), v)
    g.surface(color=g.darken(color, 1.0), roughness=0.1, Coat_Weight=1.0,
              Coat_Roughness=0.03, Coat_IOR=COAT_ETA, IOR=1.0)


checker()
wood()
marble()
