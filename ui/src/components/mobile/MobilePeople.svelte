<script lang="ts">
  // People on a phone: the contact list full width; tapping a contact shows its card full
  // screen (Back returns to the list). The desktop section does the loading and editing.
  import { mobile } from "../../lib/mobile.svelte";
  import People from "../sections/People.svelte";

  function onTap(e: MouseEvent) {
    if ((e.target as Element).closest(".listcol .row")) mobile.showDetail();
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="m-sec" class:detail={mobile.sub === "detail"} onclick={onTap}>
  <People part="main" />
</div>

<style>
  .m-sec {
    display: flex;
    min-width: 0;
  }
  .m-sec :global(.people .listcol) {
    flex: 1;
    width: auto;
    min-width: 0;
    border-right: 0;
  }
  .m-sec :global(.people .card) {
    flex: 1;
    min-width: 0;
    padding: 16px;
  }
  .m-sec:not(.detail) :global(.people > :not(.listcol)) {
    display: none;
  }
  .m-sec.detail :global(.people > .listcol) {
    display: none;
  }
</style>