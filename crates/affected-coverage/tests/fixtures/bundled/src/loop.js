export function evens(limit) {
  const out = [];
  for (let i = 0; i < limit; i++) {
    if (i % 2) continue;
    out.push(i);
  }
  return out.length > 5 ? 'many' : out;
}

export function shaken() {
  return 'never bundled';
}
