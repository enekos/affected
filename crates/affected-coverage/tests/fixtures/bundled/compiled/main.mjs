// src/loop.js
function evens(limit) {
  const out = [];
  for (let i = 0; i < limit; i++) {
    if (i % 2) continue;
    out.push(i);
  }
  return out.length > 5 ? "many" : out;
}

// src/main.js
evens(3);
//# sourceMappingURL=main.mjs.map
