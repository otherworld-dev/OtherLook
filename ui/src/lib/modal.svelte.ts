// How many dialogs (components/Dialog.svelte) are open in this window. An update waits for
// none to be open before it installs by itself (updates.svelte.ts).

export const modal = $state({ open: 0 });
