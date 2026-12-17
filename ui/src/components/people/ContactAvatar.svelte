<script lang="ts">
  import { people } from "../../lib/people.svelte";
  import { initials, personaColor } from "../../lib/format";

  let {
    id = null,
    name,
    email = null,
    hasPhoto = false,
    photo = undefined,
    size = 32,
    square = false,
  }: {
    id?: number | null;
    name: string;
    email?: string | null;
    hasPhoto?: boolean;
    /** A photo to show directly (the contact window); otherwise fetched by id. */
    photo?: string | null;
    size?: number;
    square?: boolean;
  } = $props();

  $effect(() => {
    if (photo === undefined && hasPhoto && id != null) people.requestPhoto(id);
  });

  const src = $derived(photo !== undefined ? photo : hasPhoto && id != null ? (people.photos.get(id) ?? null) : null);
  const bg = $derived(personaColor(email || name));
</script>

{#if src}
  <img class="avatar pic" class:square src={src} alt="" style="width:{size}px;height:{size}px" draggable="false" />
{:else}
  <span
    class="avatar"
    class:square
    style="width:{size}px;height:{size}px;font-size:{Math.round(size * 0.36)}px;background:{bg}"
    aria-hidden="true">{initials(name, email ?? "")}</span
  >
{/if}

<style>
  .pic {
    object-fit: cover;
    background: var(--bg-sunken);
  }
  .square {
    border-radius: var(--r);
  }
</style>
