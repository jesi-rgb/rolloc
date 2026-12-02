/**
 * Geometry for the transform pass (rotation, zoom and keystone perspective).
 */

/**
 * Zoom factor that makes a rotated and/or keystoned source fully cover its
 * output canvas, so no clamped (out-of-source) pixels ever show.
 *
 * Mirrors transform.wgsl: the source spans (sourceAspect, 1) in physical
 * units and the canvas C spans the same, swapped when the nearest 90° step is
 * odd. A centred output point q (±0.5) samples the source at
 * R(θ)·C·q / (z + k·q), with k = (perspectiveH, perspectiveV), so every
 * canvas corner must land inside the source rectangle. Mirrored by
 * `transform_cover_zoom` in `src-tauri/src/export.rs` so exports match the
 * preview.
 *
 * Returns 1 at exact 90° steps with no perspective and grows with the fine
 * angle and the keystone amount. The user's zoom multiplies on top of it.
 */
export function transformCoverZoom(
	rotationDeg: number,
	sourceAspect: number,
	perspectiveH: number,
	perspectiveV: number,
): number {
	const swapped = ((Math.round(rotationDeg / 90) % 2) + 2) % 2 === 1;
	const canvasW = swapped ? 1 : sourceAspect;
	const canvasH = swapped ? sourceAspect : 1;
	const a = (rotationDeg * Math.PI) / 180;
	const cos = Math.cos(a);
	const sin = Math.sin(a);
	let z = 1;
	for (let i = 0; i < 4; i++) {
		// Corners (-.5,-.5), (.5,-.5), (.5,.5), (-.5,.5).
		const qx = i === 1 || i === 2 ? 0.5 : -0.5;
		const qy = i >= 2 ? 0.5 : -0.5;
		const px = qx * canvasW;
		const py = qy * canvasH;
		const sx = (px * cos - py * sin) / sourceAspect;
		const sy = px * sin + py * cos;
		z = Math.max(
			z,
			2 * Math.max(Math.abs(sx), Math.abs(sy)) - (perspectiveH * qx + perspectiveV * qy),
		);
	}
	return z;
}
