// The color reduction Glide's video layer uses while the picture moves (HEVC 4:2:0, BT.709):
// brightness is kept for every pixel, color is averaged over each 2x2 block.
// `rgba` is a w*h*4 array; returns a new one. No compression is simulated, only the color loss.
export function to420(rgba, w, h) {
  const out = new Uint8ClampedArray(rgba.length);
  const cw = Math.ceil(w / 2);
  const ch = Math.ceil(h / 2);
  const cb = new Float32Array(cw * ch);
  const cr = new Float32Array(cw * ch);
  const n = new Uint8Array(cw * ch);
  const luma = new Float32Array(w * h);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const i = (y * w + x) * 4;
      const l = 0.2126 * rgba[i] + 0.7152 * rgba[i + 1] + 0.0722 * rgba[i + 2];
      const c = (y >> 1) * cw + (x >> 1);
      luma[y * w + x] = l;
      cb[c] += (rgba[i + 2] - l) / 1.8556;
      cr[c] += (rgba[i] - l) / 1.5748;
      n[c]++;
    }
  }
  for (let c = 0; c < n.length; c++) {
    cb[c] /= n[c];
    cr[c] /= n[c];
  }
  // Bilinear upsampling with chroma sited at block centers, as a video decoder's scaler does.
  const at = (p, x, y) => p[Math.min(ch - 1, Math.max(0, y)) * cw + Math.min(cw - 1, Math.max(0, x))];
  const up = (p, x, y) => {
    const fx = x / 2 - 0.25;
    const fy = y / 2 - 0.25;
    const x0 = Math.floor(fx);
    const y0 = Math.floor(fy);
    const tx = fx - x0;
    const ty = fy - y0;
    return (
      (at(p, x0, y0) * (1 - tx) + at(p, x0 + 1, y0) * tx) * (1 - ty) +
      (at(p, x0, y0 + 1) * (1 - tx) + at(p, x0 + 1, y0 + 1) * tx) * ty
    );
  };
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const i = (y * w + x) * 4;
      const l = luma[y * w + x];
      const u = up(cb, x, y);
      const v = up(cr, x, y);
      out[i] = l + 1.5748 * v;
      out[i + 1] = l - 0.1873 * u - 0.4681 * v;
      out[i + 2] = l + 1.8556 * u;
      out[i + 3] = rgba[i + 3];
    }
  }
  return out;
}
