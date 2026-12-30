<script lang="ts">
	import type { CropAspect } from "$lib/types";
	import ToggleButton from "./ToggleButton.svelte";
	import { ArrowsClockwiseIcon } from "phosphor-svelte";

	interface Props {
		/** Currently selected aspect ratio — the parent is the source of truth. */
		value: CropAspect;
		/** True when the displayed (rotated) image is taller than it is wide. */
		imagePortrait: boolean;
		/** Called when the user picks an aspect ratio or swaps its orientation. */
		onChange?: (aspect: CropAspect) => void;
	}

	let { value, imagePortrait, onChange }: Props = $props();

	interface RatioOption {
		label: string;
		value: number;
	}

	/** Landscape form (width/height ≥ 1); portrait emits the reciprocal. */
	const RATIOS: RatioOption[] = [
		{ label: "1:1", value: 1 },
		{ label: "3:2", value: 3 / 2 },
		{ label: "4:3", value: 4 / 3 },
		{ label: "16:9", value: 16 / 9 },
		{ label: "5:4", value: 5 / 4 },
	];

	/**
	 * User asked for the orientation opposite to the image's. Relative to the
	 * image so ratios picked after a 90° rotation still follow it. Lives as long
	 * as this component, i.e. one crop session.
	 */
	let swapped = $state(false);

	/** The locked ratio when it has an orientation to swap (not free, orig or 1:1). */
	const orientedRatio = $derived(
		typeof value === "number" && value !== 1 ? value : null,
	);

	/** Orientation the next picked ratio gets. */
	const nextPortrait = $derived(imagePortrait !== swapped);

	const portrait = $derived(
		orientedRatio === null ? nextPortrait : orientedRatio < 1,
	);

	function approxEq(a: number, b: number): boolean {
		return Math.abs(a - b) < 1e-4;
	}

	/** Whether a given landscape ratio is selected, in either orientation. */
	function ratioActive(v: number): boolean {
		if (typeof value !== "number") return false;
		return approxEq(value, v) || approxEq(value, 1 / v);
	}

	function selectRatio(v: number): void {
		onChange?.(nextPortrait ? 1 / v : v);
	}

	function swapOrientation(): void {
		if (orientedRatio === null) return;
		swapped = !portrait !== imagePortrait;
		onChange?.(1 / orientedRatio);
	}
</script>

<!--
	CropAspectControls
	Crop aspect-ratio lock. Ratios default to the image's own orientation; the
	Portrait / Landscape button swaps it.
-->

<div class="flex items-center justify-between">
	<span class="text-xs text-content-subtle">Aspect ratio</span>
	<button
		onclick={swapOrientation}
		disabled={orientedRatio === null}
		title="Swap orientation (portrait / landscape)"
		aria-label="Swap orientation"
		class="flex items-center gap-xs text-xs transition
		       text-content-subtle hover:text-content
		       disabled:opacity-30 disabled:cursor-not-allowed"
	>
		<ArrowsClockwiseIcon size={12} />
		{portrait ? "Portrait" : "Landscape"}
	</button>
</div>
<div class="grid grid-cols-4 gap-xs">
	<ToggleButton
		active={value == null}
		onclick={() => onChange?.(null)}
		title="Free-form crop"
		block
	>
		Free
	</ToggleButton>
	<ToggleButton
		active={value === "original"}
		onclick={() => onChange?.("original")}
		title="Lock to the image's native aspect ratio"
		block
	>
		Orig
	</ToggleButton>
	{#each RATIOS as ratio (ratio.label)}
		<ToggleButton
			active={ratioActive(ratio.value)}
			onclick={() => selectRatio(ratio.value)}
			title="Lock to {ratio.label}"
			block
		>
			{ratio.label}
		</ToggleButton>
	{/each}
</div>
