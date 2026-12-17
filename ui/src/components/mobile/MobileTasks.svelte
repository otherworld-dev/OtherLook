<script lang="ts">
  // Tasks on a phone: the task list full width; tapping a task shows its details full
  // screen (Back returns to the list). The desktop section does the loading and editing.
  import { mobile } from "../../lib/mobile.svelte";
  import Tasks from "../sections/Tasks.svelte";

  function onTap(e: MouseEvent) {
    const t = e.target as Element;
    if (t.closest(".tr") && !t.closest("button, input")) mobile.showDetail();
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="m-sec" class:detail={mobile.sub === "detail"} onclick={onTap}>
  <Tasks part="main" />
</div>

<style>
  .m-sec {
    display: flex;
    min-width: 0;
  }
  .m-sec :global(.tasks > *) {
    flex: 1;
    min-width: 0;
    width: auto;
    max-width: none;
    border-left: 0;
  }
  /* Two-line rows, as phone lists are: the subject over its due date, between a 48px tick box
     and flag, with no folder column and no column headings. */
  .m-sec :global(.th) {
    display: none;
  }
  .m-sec :global(.tr) {
    grid-template-columns: 48px 14px minmax(0, 1fr) 48px;
    grid-template-areas: "tick pri subj flag" "tick pri due flag";
    align-content: center;
    column-gap: 4px;
    row-gap: 1px;
    height: auto;
    min-height: 64px;
    padding: 6px 4px;
    min-width: 0;
  }
  .m-sec :global(.tr > :nth-child(1)) {
    grid-area: tick;
  }
  .m-sec :global(.tr > :nth-child(2)) {
    grid-area: pri;
  }
  .m-sec :global(.tr > :nth-child(3)) {
    grid-area: subj;
  }
  .m-sec :global(.tr > :nth-child(4)) {
    grid-area: due;
  }
  .m-sec :global(.tr > :nth-child(5)) {
    display: none;
  }
  .m-sec :global(.tr > :nth-child(6)) {
    grid-area: flag;
  }
  .m-sec :global(.quick) {
    grid-template-columns: 48px 14px minmax(0, 1fr);
    column-gap: 4px;
    padding: 0 12px 0 4px;
    min-width: 0;
  }
  .m-sec:not(.detail) :global(.tasks > .detail) {
    display: none;
  }
  .m-sec.detail :global(.tasks > :not(.detail)) {
    display: none;
  }
</style>