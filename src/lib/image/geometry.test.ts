import { describe, it, expect } from 'vitest';
import { transformCoverZoom } from '$lib/image/geometry';

/**
 * Where each output-canvas corner samples the source, per transform.wgsl,
 * in source-normalized units (inside ⇔ both coords within [-0.5, 0.5]).
 */
function cornerSamples(
	rotationDeg: number,
	aspect: number,
	zoom: number,
	perspectiveH: number,
	perspectiveV: number,
): [number, number][] {
	const swapped = ((Math.round(rotationDeg / 90) % 2) + 2) % 2 === 1;
	const cw = swapped ? 1 : aspect;
	const ch = swapped ? aspect : 1;
	const a = (rotationDeg * Math.PI) / 180;
	return [
		[-0.5, -0.5],
		[0.5, -0.5],
		[0.5, 0.5],
		[-0.5, 0.5],
	].map(([u, v]) => {
		const d = zoom + perspectiveH * u + perspectiveV * v;
		const px = (u / d) * cw;
		const py = (v / d) * ch;
		const rx = px * Math.cos(a) - py * Math.sin(a);
		const ry = px * Math.sin(a) + py * Math.cos(a);
		return [rx / aspect, ry];
	});
}

describe('transformCoverZoom', () => {
	const cases: [number, number, number, number][] = [];
	for (const aspect of [1.5, 2 / 3, 1, 16 / 9]) {
		for (const rotation of [0.3, -4, 12, 45, -45, 90, 93.5, -97, 180, 177, 268]) {
			for (const [ph, pv] of [
				[0, 0],
				[0, 0.4],
				[-0.3, 0.4],
				[0.25, -0.5],
			]) {
				cases.push([rotation, aspect, ph, pv]);
			}
		}
	}

	it.each(cases)(
		'covers the canvas exactly at %f° (aspect %f, perspective %f / %f)',
		(rotation, aspect, ph, pv) => {
			const zoom = transformCoverZoom(rotation, aspect, ph, pv);
			const extent = Math.max(
				...cornerSamples(rotation, aspect, zoom, ph, pv).map(([x, y]) =>
					Math.max(Math.abs(x), Math.abs(y)),
				),
			);
			// Every corner inside the source, and the tightest corner on its edge.
			expect(extent).toBeCloseTo(0.5, 9);
		},
	);

	it('is 1 at exact 90° steps', () => {
		for (const rotation of [0, 90, -90, 180, 270]) {
			expect(transformCoverZoom(rotation, 1.5, 0, 0)).toBeCloseTo(1, 12);
		}
	});

	it.each([
		[0, 1.5, 0, 0, 1],
		[12, 1.5, 0, 0, 1.290015],
		[0, 1.5, 0, 0.4, 1.2],
		[0, 1.5, -0.3, 0.4, 1.35],
		[90, 1.5, 0, 0.4, 1.2],
		[90, 1.5, 0.2, 0, 1.1],
		[5, 1.5, 0.1, -0.2, 1.204299],
		[-97, 2 / 3, -0.25, 0.5, 1.55035],
	])(
		'matches the reference value at %f° (aspect %f, perspective %f / %f)',
		(rotation, aspect, ph, pv, expected) => {
			expect(transformCoverZoom(rotation, aspect, ph, pv)).toBeCloseTo(expected, 5);
		},
	);
});
