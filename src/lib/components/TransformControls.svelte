<script lang="ts">
	import type { CropAspect, TransformParams } from "$lib/types";
	import { DEFAULT_TRANSFORM } from "$lib/types";
	import { untrack } from "svelte";
	import { slide } from "svelte/transition";
	import { cubicOut } from "svelte/easing";
	import CropAspectControls from "./CropAspectControls.svelte";
	import LabeledRange from "./LabeledRange.svelte";
	import ToggleButton from "./ToggleButton.svelte";
	import {
		ArrowCounterClockwiseIcon,
		ArrowClockwiseIcon,
		SpinnerIcon,
		CropIcon,
		FlipHorizontalIcon,
		FlipVerticalIcon,
	} from "phosphor-svelte";

	interface Props {
		value: TransformParams;
		/** Called on every change — for live preview. */
		onChange: (p: TransformParams) => void;
		/**
		 * Called when the user commits a change (e.g. releases a slider).
		 * Trigger IDB persist + history push here.
		 * Falls back to `onChange` if not provided.
		 */
		onCommit?: (p: TransformParams) => void;
		/**
		 * Called when a fine-rotation or perspective slider drag starts/ends.
		 * Useful for showing an alignment grid.
		 */
		onAlignDrag?: (dragging: boolean) => void;
		/** Called when user clicks the Auto button to detect horizon lines. */
		onAutoStraighten?: () => void;
		/** Whether horizon detection is currently in progress. */
		detectingHorizon?: boolean;
		/** Called when the user clicks the Crop button to toggle crop mode. */
		onToggleCrop?: () => void;
		/** When true (crop mode active), the aspect-ratio and perspective controls are shown. */
		cropActive?: boolean;
		/** Currently selected crop aspect ratio (drives the active button state). */
		cropAspect?: CropAspect;
		/** True when the displayed (rotated) image is portrait; new crop ratios follow it. */
		imagePortrait?: boolean;
		/** Called when the user picks a crop aspect ratio. */
		onCropAspectChange?: (aspect: CropAspect) => void;
	}

	let {
		value,
		onChange,
		onCommit,
		onAlignDrag,
		onAutoStraighten,
		detectingHorizon = false,
		onToggleCrop,
		cropActive = false,
		cropAspect = null,
		imagePortrait = false,
		onCropAspectChange,
	}: Props = $props();

	// ─── Local reactive copies ─────────────────────────────────────────────────

	let rotation = $state(untrack(() => value.rotation));
	let flipH = $state(untrack(() => value.flipH));
	let flipV = $state(untrack(() => value.flipV));
	let zoom = $state(untrack(() => value.zoom ?? 1));
	let perspectiveH = $state(untrack(() => value.perspectiveH));
	let perspectiveV = $state(untrack(() => value.perspectiveV));

	// Re-sync when parent swaps to a different frame
	$effect(() => {
		rotation = value.rotation;
		flipH = value.flipH;
		flipV = value.flipV;
		zoom = value.zoom ?? 1;
		perspectiveH = value.perspectiveH;
		perspectiveV = value.perspectiveV;
	});

	/** Build the current params object. */
	function currentParams(): TransformParams {
		return {
			rotation,
			flipH,
			flipV,
			zoom,
			perspectiveH,
			perspectiveV,
		};
	}

	/** Called on every change — live preview, no IDB write. */
	function emit(): void {
		onChange(currentParams());
	}

	/** Called on commit — triggers IDB persist + history push. */
	function commit(): void {
		(onCommit ?? onChange)(currentParams());
	}

	function rotateLeft(): void {
		rotation -= 90;
		emit();
		commit();
	}

	function rotateRight(): void {
		rotation += 90;
		emit();
		commit();
	}

	function toggleFlipH(): void {
		flipH = !flipH;
		emit();
		commit();
	}

	function toggleFlipV(): void {
		flipV = !flipV;
		emit();
		commit();
	}

	function reset(): void {
		const d = DEFAULT_TRANSFORM;
		rotation = d.rotation;
		flipH = d.flipH;
		flipV = d.flipV;
		perspectiveH = d.perspectiveH;
		perspectiveV = d.perspectiveV;
		zoom = d.zoom;
		commit();
	}

	/** Label showing the total rotation. */
	const rotationLabel = $derived.by(() => {
		// Normalize to -180 to +180 for display
		let displayRot = rotation % 360;
		if (displayRot > 180) displayRot -= 360;
		if (displayRot < -180) displayRot += 360;

		// Show integer if it's a clean multiple of 90, otherwise one decimal
		if (displayRot === Math.round(displayRot)) {
			return `${displayRot}°`;
		}
		return `${displayRot.toFixed(1)}°`;
	});

	const isDefault = $derived(
		rotation === DEFAULT_TRANSFORM.rotation &&
			flipH === DEFAULT_TRANSFORM.flipH &&
			flipV === DEFAULT_TRANSFORM.flipV &&
			zoom === DEFAULT_TRANSFORM.zoom &&
			perspectiveH === DEFAULT_TRANSFORM.perspectiveH &&
			perspectiveV === DEFAULT_TRANSFORM.perspectiveV,
	);

	/**
	 * Fine rotation slider value: the fractional part after removing 90° steps.
	 * E.g., rotation=95 → fine=5, rotation=-100 → fine=-10
	 */
	const fineValue = $derived.by(() => {
		// Find nearest 90° step
		const nearest90 = Math.round(rotation / 90) * 90;
		return rotation - nearest90;
	});

	/**
	 * Handle fine rotation slider change.
	 * Adjusts the total rotation while preserving the 90° base.
	 */
	function onFineChange(fine: number): void {
		const nearest90 = Math.round(rotation / 90) * 90;
		rotation = nearest90 + fine;
		emit();
	}

	/**
	 * Handle zoom slider change.
	 * Zoom crops in from center — values 1.0 (no zoom) to 3.0 (3x zoom).
	 */
	function onZoomChange(z: number): void {
		zoom = z;
		emit();
	}

	/** Handle vertical keystone slider change (positive magnifies the bottom). */
	function onPerspectiveVChange(v: number): void {
		perspectiveV = v;
		emit();
	}

	/** Handle horizontal keystone slider change (positive magnifies the right). */
	function onPerspectiveHChange(v: number): void {
		perspectiveH = v;
		emit();
	}
</script>

<!--
	TransformControls
	Crop toggle + aspect ratio, rotation (90° buttons + fine slider),
	perspective (vertical / horizontal keystone sliders, crop mode only), flip,
	and zoom controls.

	The crop-only blocks sit in gapless wrappers and carry their spacing as
	padding: `slide` animates padding, but a flex gap would vanish in one jump
	when the block unmounts.
-->

<div class="flex flex-col gap-base">
	<!-- ── Header: section title + inline reset ─────────────────────────────── -->
	<div class="flex items-center justify-between">
		<h3
			class="text-xs font-semibold text-content-muted uppercase tracking-wider"
		>
			Transform
		</h3>
		{#if !isDefault}
			<button
				onclick={reset}
				class="text-xs text-content-subtle hover:text-content transition"
			>
				Reset
			</button>
		{/if}
	</div>

	<div class="flex flex-col">
	<!-- ── Crop toggle button ────────────────────────────────────────────────── -->
	{#if onToggleCrop}
		<ToggleButton
			active={cropActive}
			onclick={onToggleCrop}
			title="Toggle crop mode (C)"
			block
		>
			<CropIcon size={14} />
			{cropActive ? "Exit Crop" : "Crop"}
		</ToggleButton>
	{/if}

	<!-- ── Crop aspect ratio (only in crop mode) ─────────────────────────────── -->
	{#if cropActive}
		<div
			class="flex flex-col gap-xs pt-base"
			transition:slide={{ duration: 200, easing: cubicOut }}
		>
			<CropAspectControls
				value={cropAspect}
				{imagePortrait}
				onChange={onCropAspectChange}
			/>
		</div>
	{/if}
	</div>

	<div class="flex flex-col">
	<!-- ── Rotation group (buttons + fine slider) ───────────────────────────── -->
	<div class="flex flex-col gap-xs">
		<!-- 90° rotation + auto buttons -->
		<div class="flex items-center gap-xs">
		<button
			onclick={rotateRight}
			title="Rotate 90° counter-clockwise"
			aria-label="Rotate left"
			class="flex-1 flex items-center justify-center gap-xs
			       px-sm py-xs rounded border text-xs transition
			       border-base-subtle text-content-muted
			       hover:border-content-muted hover:text-content"
		>
			<ArrowCounterClockwiseIcon size={14} />
		</button>
		{#if onAutoStraighten}
			<button
				onclick={onAutoStraighten}
				disabled={detectingHorizon}
				title="Detect horizon/vertical lines for auto-straighten"
				aria-label="Auto straighten"
				class="flex-1 flex items-center justify-center gap-xs
				       px-sm py-xs rounded border text-xs transition
				       border-base-subtle text-content-muted
				       hover:border-content-muted hover:text-content
				       disabled:opacity-50 disabled:cursor-wait"
			>
				{#if detectingHorizon}
					<SpinnerIcon size={14} class="animate-spin" />
				{:else}
					Auto
				{/if}
			</button>
		{/if}
		<button
			onclick={rotateLeft}
			title="Rotate 90° clockwise"
			aria-label="Rotate right"
			class="flex-1 flex items-center justify-center gap-xs
			       px-sm py-xs rounded border text-xs transition
			       border-base-subtle text-content-muted
			       hover:border-content-muted hover:text-content"
		>
			<ArrowClockwiseIcon size={14} />
		</button>
	</div>

	<!-- ── Fine rotation slider ─────────────────────────────────────────────── -->
	<LabeledRange
		id="transform-fine-rotation"
		label="Fine"
		min={-45}
		max={45}
		step={0.1}
		value={fineValue}
		defaultValue={0}
		onchange={onFineChange}
		oncommit={commit}
		ondragstart={() => onAlignDrag?.(true)}
		ondragend={() => onAlignDrag?.(false)}
		signed
		hideHeader
		fat
	/>
	</div>

	<!-- ── Perspective (keystone) sliders, side by side (only in crop mode) ─── -->
	{#if cropActive}
	<div
		class="flex flex-col gap-xs pt-base"
		transition:slide={{ duration: 200, easing: cubicOut }}
	>
		<span class="text-xs text-content-subtle">Perspective</span>
		<div class="grid grid-cols-2 gap-sm">
		<LabeledRange
			id="transform-perspective-v"
			label="Vertical"
			min={-0.5}
			max={0.5}
			step={0.01}
			value={perspectiveV}
			defaultValue={0}
			onchange={onPerspectiveVChange}
			oncommit={commit}
			ondragstart={() => onAlignDrag?.(true)}
			ondragend={() => onAlignDrag?.(false)}
			signed
			fat
		/>
		<LabeledRange
			id="transform-perspective-h"
			label="Horizontal"
			min={-0.5}
			max={0.5}
			step={0.01}
			value={perspectiveH}
			defaultValue={0}
			onchange={onPerspectiveHChange}
			oncommit={commit}
			ondragstart={() => onAlignDrag?.(true)}
			ondragend={() => onAlignDrag?.(false)}
			signed
			fat
		/>
		</div>
	</div>
	{/if}
	</div>

	<!-- ── Flip buttons ─────────────────────────────────────────────────────── -->
	<div class="flex items-center gap-xs">
		<ToggleButton
			active={flipH}
			onclick={toggleFlipH}
			title="Flip horizontal"
			aria-label="Flip horizontal"
			fill
			block
		>
			<FlipHorizontalIcon size={14} />
			H
		</ToggleButton>
		<ToggleButton
			active={flipV}
			onclick={toggleFlipV}
			title="Flip vertical"
			aria-label="Flip vertical"
			fill
			block
		>
			<FlipVerticalIcon size={14} />
			V
		</ToggleButton>
	</div>

	<!-- ── Zoom slider ──────────────────────────────────────────────────────── -->
	<LabeledRange
		id="transform-zoom"
		label="Zoom"
		min={1}
		max={3}
		step={0.01}
		value={zoom}
		defaultValue={1}
		onchange={onZoomChange}
		oncommit={commit}
		fat
	/>

</div>
