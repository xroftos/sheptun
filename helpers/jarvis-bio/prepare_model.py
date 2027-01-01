#!/usr/bin/env python3
"""prepare_model.py b0-vox2-lm.onnx redimnet2-b0.onnx
Фиксирует вход на 3 с (48000 отсчётов) и сворачивает вычисления форм. Веса те же."""
import sys, onnx
from onnxsim import simplify
m = onnx.load(sys.argv[1])
del m.graph.value_info[:]
d = m.graph.output[0].type.tensor_type.shape.dim
d[0].dim_value, d[1].dim_value = 1, 192
s, ok = simplify(m, overwrite_input_shapes={"input_values": [1, 48000]}, perform_optimization=False)
assert ok, "упрощённая модель не совпала с исходной"
del s.graph.value_info[:]

# tract 0.22 не знает Gelu (opset 20): раскладываем на Erf/Tanh из тех же формул ONNX.
import numpy as np
from onnx import helper, numpy_helper
for name, v in [("half", 0.5), ("one", 1.0), ("rsqrt2", 0.5**0.5), ("rsqrt2pi", (2/np.pi)**0.5), ("c3", 0.044715)]:
    s.graph.initializer.append(numpy_helper.from_array(np.array(v, np.float32), "gelu_" + name))
nodes = []
for i, n in enumerate(s.graph.node):
    if n.op_type != "Gelu":
        nodes.append(n)
        continue
    x, y, p = n.input[0], n.output[0], f"gelu{i}_"
    approx = any(a.name == "approximate" and a.s == b"tanh" for a in n.attribute)
    def add(op, inputs, out):
        nodes.append(helper.make_node(op, inputs, [out], name=p + out))
        return out
    if approx:
        cube = add("Mul", [add("Mul", [x, x], p + "sq"), x], p + "cube")
        arg = add("Add", [x, add("Mul", [cube, "gelu_c3"], p + "k")], p + "sum")
        f = add("Tanh", [add("Mul", [arg, "gelu_rsqrt2pi"], p + "arg")], p + "f")
    else:
        f = add("Erf", [add("Mul", [x, "gelu_rsqrt2"], p + "arg")], p + "f")
    add("Mul", [add("Mul", [x, "gelu_half"], p + "hx"), add("Add", [f, "gelu_one"], p + "f1")], y)
del s.graph.node[:]
s.graph.node.extend(nodes)
onnx.checker.check_model(s)
onnx.save(s, sys.argv[2])
