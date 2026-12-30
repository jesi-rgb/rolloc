<script lang="ts">
	import { onMount } from 'svelte';
	import { getJobs, isJobActive } from '$lib/jobs.svelte';
	import { clearError, getError, installUpdate, isDownloading } from '$lib/updater.svelte';

	interface Props {
		version: string;
		onClose: () => void;
	}

	let { version, onClose }: Props = $props();

	const updating      = $derived(isDownloading());
	const updateError   = $derived(getError());
	const exportsActive = $derived(getJobs().some((job) => isJobActive(job.status)));

	let confirmButton: HTMLButtonElement | undefined = $state();

	onMount(() => {
		clearError();
		confirmButton?.focus();
	});

	/**
	 * Runs in the capture phase so the page's window-level shortcuts cannot edit
	 * frames behind the dialog while the app is about to restart.
	 */
	function onKeyDown(e: KeyboardEvent): void {
		e.stopImmediatePropagation();
		if (e.key === 'Escape' && !updating) onClose();
	}
</script>

<svelte:window onkeydowncapture={onKeyDown} />

<div
	class="fixed inset-0 z-50 flex items-center justify-center bg-scrim backdrop-blur-sm"
	role="dialog"
	aria-modal="true"
	aria-labelledby="update-dialog-title"
	aria-describedby="update-dialog-message"
>
	<div class="w-full max-w-md rounded-xl bg-surface border border-base-subtle
	            shadow-xl p-l space-y-base">
		<h2 id="update-dialog-title" class="text-l font-semibold text-content">
			Update to v{version}
		</h2>

		<p id="update-dialog-message" class="text-sm text-content-muted">
			Rolloc will download the update, then close and reopen to finish installing it.
		</p>

		{#if exportsActive}
			<p class="text-sm text-danger">
				An export is still running. Updating now will interrupt it.
			</p>
		{/if}

		{#if updateError}
			<p class="text-sm text-danger" role="alert">Update failed: {updateError}</p>
		{/if}

		<div class="flex gap-sm justify-end pt-1">
			<button
				onclick={onClose}
				disabled={updating}
				class="px-base py-sm text-sm rounded-lg text-content-muted
				       hover:text-content hover:bg-base-subtle
				       disabled:opacity-50 disabled:cursor-not-allowed transition"
			>Not now</button>
			<button
				bind:this={confirmButton}
				onclick={installUpdate}
				disabled={updating}
				class="px-base py-sm text-sm font-medium rounded-lg bg-primary text-primary-content
				       hover:bg-primary-muted disabled:opacity-50 disabled:cursor-not-allowed transition"
			>
				{updating ? 'Updating…' : 'Update and reopen'}
			</button>
		</div>
	</div>
</div>
