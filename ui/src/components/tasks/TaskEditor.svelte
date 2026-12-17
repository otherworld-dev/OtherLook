<script lang="ts">
  import { tasks, blankTask, dueDays, priorityName, statusOf, STATUS, STATUS_TAGS, type Status } from "../../lib/tasks.svelte";
  import { allDayUnix, davState, isoDay, localDay, parseIsoDay } from "../../lib/dav.svelte";
  import type { Task } from "../../lib/types-dav";
  import { errText } from "../../lib/format";
  import Dialog from "../Dialog.svelte";
  import Icon from "../Icon.svelte";

  let { initial }: { initial: Task } = $props();

  // svelte-ignore state_referenced_locally
  const original = $state.snapshot(initial) as Task;
  let t = $state<Task>(structuredClone(original));
  let error = $state("");
  let saving = $state(false);
  let askSave = $state(false);
  let tagText = $state("");

  const isNew = $derived(t.id == null);
  const ro = $derived(tasks.isReadOnly(original.collectionId));
  const lists = $derived(davState.taskLists.filter((l) => !l.readOnly || l.id === original.collectionId));
  const dirty = $derived(JSON.stringify($state.snapshot(t)) !== JSON.stringify(original));
  const parent = $derived(t.parentUid ? tasks.all.find((x) => x.uid === t.parentUid) : null);

  // ---- Dates: <input type=date> plus an optional due time ------------------------------
  const tf = (u: number) => {
    const d = new Date(u * 1000);
    return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  };
  let dueDate = $state(original.due == null ? "" : isoDay(localDay(original.due, original.allDay)));
  let dueTime = $state(original.due != null && !original.allDay ? tf(original.due) : "");
  let startDate = $state(original.start == null ? "" : isoDay(localDay(original.start, original.allDay)));
  /** The start has no time field: a timed start keeps its time of day when its date moves. */
  const startTime = original.start != null && !original.allDay ? tf(original.start) : "";

  function stamp(day: string, time: string, allDay: boolean): number | null {
    const d = parseIsoDay(day);
    if (!d) return null;
    if (allDay) return allDayUnix(d);
    const [h, m] = (time || "00:00").split(":").map(Number);
    return Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate(), h, m).getTime() / 1000);
  }
  // Only rewrite the dates once the user touches them, so an untouched task saves as it was.
  let datesTouched = $state(false);
  $effect(() => {
    const [dd, dt, sd] = [dueDate, dueTime, startDate];
    if (!datesTouched) return;
    const allDay = !dt || !dd;
    t.allDay = allDay;
    t.due = stamp(dd, dt, allDay);
    t.start = stamp(sd, startTime, allDay);
  });

  // ---- Status, priority, % complete ----------------------------------------------------
  const status = $derived(statusOf(t));
  function setStatus(s: Status) {
    t.tags = t.tags.filter((x) => !STATUS_TAGS[x]);
    t.completed = s === "completed";
    if (s === "completed") t.percent = 100;
    else if (s === "notStarted") t.percent = 0;
    else if (s === "inProgress") t.percent = t.percent > 0 && t.percent < 100 ? t.percent : 25;
    else {
      if (t.percent === 100) t.percent = 0;
      t.tags.push(s === "waiting" ? "Waiting" : "Deferred");
    }
    t.completedAt = t.completed ? (original.completedAt ?? Math.floor(Date.now() / 1000)) : null;
  }
  function setPercent(v: number) {
    const p = Math.max(0, Math.min(100, Math.round(Number.isFinite(v) ? v : 0)));
    t.percent = p;
    t.completed = p === 100;
    t.completedAt = t.completed ? (original.completedAt ?? Math.floor(Date.now() / 1000)) : null;
  }
  const prio = $derived(priorityName(t.priority));
  function setPriority(p: "high" | "normal" | "low") {
    if (priorityName(original.priority) === p) t.priority = original.priority;
    else t.priority = p === "high" ? 1 : p === "low" ? 9 : 5;
  }

  // ---- Tags ----------------------------------------------------------------------------
  function addTag(v = tagText) {
    const x = v.trim().replace(/,+$/, "");
    if (x && !t.tags.includes(x)) t.tags.push(x);
    tagText = "";
  }
  function tagKey(e: KeyboardEvent) {
    if (e.key === "Enter" || e.key === ",") {
      e.preventDefault();
      addTag();
    } else if (e.key === "Backspace" && !tagText && t.tags.length) t.tags.pop();
  }
  const knownTags = $derived([...new Set(tasks.all.flatMap((x) => x.tags))].filter((x) => !t.tags.includes(x)).sort());

  // ---- Banner --------------------------------------------------------------------------
  const banner = $derived.by(() => {
    if (t.completed) return { late: false, text: "This task is complete." };
    const n = dueDays(t);
    if (n == null) return null;
    if (n < 0) return { late: true, text: `Overdue by ${-n} ${n === -1 ? "day" : "days"}.` };
    if (n === 0) return { late: false, text: "Due today." };
    if (n === 1) return { late: false, text: "Due tomorrow." };
    return { late: false, text: `Due in ${n} days.` };
  });

  // ---- Save / close --------------------------------------------------------------------
  async function save() {
    if (saving || ro) return;
    error = "";
    if (!t.title.trim()) {
      error = "Give the task a subject.";
      return;
    }
    if (t.start != null && t.due != null && t.start > t.due) {
      error = "The start date is after the due date.";
      return;
    }
    if (tagText.trim()) addTag();
    saving = true;
    try {
      await tasks.save($state.snapshot(t) as Task);
      tasks.editor = null;
    } catch (e) {
      error = errText(e);
      askSave = false;
    } finally {
      saving = false;
    }
  }

  function close() {
    if (dirty && !ro && !askSave) {
      askSave = true;
      return;
    }
    tasks.editor = null;
  }

  function onKey(e: KeyboardEvent) {
    if (((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") || (e.altKey && e.key.toLowerCase() === "s")) {
      e.preventDefault();
      void save();
    }
  }

  function markComplete() {
    setStatus("completed");
    void save();
  }

  function addSubtask() {
    if (t.id == null) return;
    tasks.editor = { task: { ...blankTask(t.collectionId), parentUid: t.uid } };
  }
</script>

<Dialog title="{t.title.trim() || 'Untitled'} – Task" width={760} height={620} flush onclose={close}>
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="ted" onkeydown={onKey}>
    <div class="tools" role="toolbar" aria-label="Task">
      <button class="tb" disabled={ro || saving} onclick={() => void save()} title="Save & Close (Ctrl+S)"><Icon name="save" size={20} /><span>Save &amp; Close</span></button>
      <button
        class="tb"
        disabled={ro || isNew}
        onclick={() => {
          const id = t.id;
          tasks.editor = null;
          tasks.remove(id);
        }}><Icon name="delete" size={20} /><span>Delete</span></button
      >
      <span class="sep"></span>
      <button class="tb" disabled={ro || t.completed} onclick={markComplete}><Icon name="complete" size={20} /><span>Mark Complete</span></button>
      <button class="tb" disabled={ro || isNew || !!t.parentUid} onclick={addSubtask} title="Add a subtask"><Icon name="subtask" size={20} /><span>Subtask</span></button>
      <span class="sep"></span>
      <div class="imp">
        <button class="ib" class:on={prio === "high"} disabled={ro} onclick={() => setPriority(prio === "high" ? "normal" : "high")} aria-pressed={prio === "high"}>
          <span class="hi">!</span> High Importance
        </button>
        <button class="ib" class:on={prio === "low"} disabled={ro} onclick={() => setPriority(prio === "low" ? "normal" : "low")} aria-pressed={prio === "low"}>
          <span class="lo">↓</span> Low Importance
        </button>
      </div>
    </div>

    {#if askSave}
      <div class="bar ask" role="alert">
        <Icon name="info" size={16} />
        <span>Save the changes to this task?</span>
        <button class="btn small primary" onclick={() => void save()}>Save</button>
        <button class="btn small" onclick={() => (tasks.editor = null)}>Don't Save</button>
        <button class="btn small" onclick={() => (askSave = false)}>Cancel</button>
      </div>
    {:else if error}
      <div class="bar" role="alert"><Icon name="warning" size={16} /><span>{error}</span></div>
    {:else if ro}
      <div class="bar info"><Icon name="info" size={16} /><span>{tasks.listName(original.collectionId)} is read-only on your Nextcloud.</span></div>
    {:else if banner}
      <div class="bar info" class:late={banner.late}><Icon name={banner.late ? "warning" : "info"} size={16} /><span>{banner.text}</span></div>
    {/if}

    {#if t.linkedMessageId || t.isRecurring || parent}
      <div class="links">
        {#if t.linkedMessageId}
          <button class="link-btn" onclick={() => void tasks.openLinkedMessage(t)}><Icon name="mail" size={14} /> Open the email</button>
        {/if}
        {#if parent}<span class="muted"><Icon name="subtask" size={13} /> Subtask of {parent.title}</span>{/if}
        {#if t.isRecurring}<span class="muted"><Icon name="repeat" size={13} /> Repeats: completing it moves it on to the next date</span>{/if}
      </div>
    {/if}

    <fieldset class="form" disabled={ro}>
      <div class="row subj">
        <label for="ted-subj">Subject</label>
        <input id="ted-subj" class="input" bind:value={t.title} data-autofocus />
      </div>
      <div class="row two">
        <label for="ted-start">Start date</label>
        <div class="dt">
          <input id="ted-start" class="input" type="date" bind:value={startDate} oninput={() => (datesTouched = true)} />
        </div>
        <label for="ted-status">Status</label>
        <select id="ted-status" class="select" value={status} onchange={(e) => setStatus(e.currentTarget.value as Status)}>
          {#each STATUS as [v, l]}<option value={v}>{l}</option>{/each}
        </select>
      </div>
      <div class="row two">
        <label for="ted-due">Due date</label>
        <div class="dt">
          <input id="ted-due" class="input" type="date" bind:value={dueDate} oninput={() => (datesTouched = true)} />
          <input class="input tm" type="time" bind:value={dueTime} oninput={() => (datesTouched = true)} disabled={!dueDate} aria-label="Due time (optional)" title="Due time (optional)" />
        </div>
        <label for="ted-prio">Priority</label>
        <div class="pp">
          <select id="ted-prio" class="select" value={prio} onchange={(e) => setPriority(e.currentTarget.value as "high" | "normal" | "low")}>
            <option value="low">Low</option>
            <option value="normal">Normal</option>
            <option value="high">High</option>
          </select>
          <label class="pct">
            <span>% Complete</span>
            <input class="input" type="number" min="0" max="100" step="25" value={t.percent} onchange={(e) => setPercent(e.currentTarget.valueAsNumber)} />
          </label>
        </div>
      </div>
      <div class="row two">
        <label for="ted-list">In folder</label>
        <select id="ted-list" class="select" bind:value={t.collectionId}>
          {#each lists as l (l.id)}<option value={l.id}>{l.name}</option>{/each}
        </select>
        <label for="ted-tags">Tags</label>
        <div class="tags">
          {#each t.tags as tag, i (tag)}
            <span class="chip">{tag}<button type="button" title="Remove {tag}" onclick={() => t.tags.splice(i, 1)}><Icon name="close" size={11} /></button></span>
          {/each}
          <input id="ted-tags" class="tinput" bind:value={tagText} onkeydown={tagKey} onblur={() => tagText.trim() && addTag()} placeholder={t.tags.length ? "" : "Add a tag…"} list="ted-known" />
          <datalist id="ted-known">{#each knownTags as k}<option value={k}></option>{/each}</datalist>
        </div>
      </div>
      <textarea class="input notes" bind:value={t.description} aria-label="Notes" placeholder="Notes"></textarea>
    </fieldset>
  </div>
</Dialog>

<style>
  .ted {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .tools {
    flex: none;
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 4px 16px 6px;
    border-bottom: 1px solid var(--border);
    background: var(--bg-ribbon);
  }
  .tb {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 2px;
    min-width: 58px;
    height: 50px;
    padding: 5px 6px 0;
    border: 1px solid transparent;
    border-radius: var(--r);
    background: none;
    font-size: 11.5px;
    color: var(--fg);
  }
  .tb:hover:not(:disabled) {
    background: var(--hover);
  }
  .tb:disabled {
    color: var(--fg-disabled);
  }
  .tb:disabled :global(.icon) {
    opacity: 0.45;
  }
  .sep {
    width: 1px;
    height: 36px;
    margin: 0 6px;
    background: var(--divider);
  }
  .imp {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .ib {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 22px;
    padding: 0 8px 0 6px;
    border: 1px solid transparent;
    border-radius: var(--r);
    background: none;
    font-size: 12px;
    color: var(--fg);
  }
  .ib span {
    width: 12px;
    text-align: center;
  }
  .ib:hover:not(:disabled) {
    background: var(--hover);
  }
  .ib.on {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 35%, transparent);
  }
  .hi {
    color: var(--danger);
    font-weight: 800;
  }
  .lo {
    color: var(--accent-text);
    font-weight: 700;
  }
  .bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 32px;
    padding: 4px 16px;
    background: var(--info-bg);
    border-bottom: 1px solid var(--info-border);
    color: var(--info-fg);
  }
  .bar span {
    flex: 1;
  }
  .bar.info,
  .bar.ask {
    background: var(--accent-soft);
    border-bottom-color: var(--border);
    color: var(--fg);
  }
  .bar.info :global(.icon),
  .bar.ask :global(.icon) {
    color: var(--accent-text);
  }
  .bar.info.late {
    background: var(--danger-bg);
    color: var(--danger);
  }
  .bar.info.late :global(.icon) {
    color: var(--danger);
  }
  .links {
    flex: none;
    display: flex;
    align-items: center;
    gap: 18px;
    padding: 8px 20px 0;
    font-size: 12.5px;
  }
  .links .link-btn,
  .links span {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .form {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
    margin: 0;
    padding: 14px 20px 18px;
    border: 0;
  }
  .row {
    display: grid;
    align-items: center;
    column-gap: 12px;
  }
  .row label,
  .pct span {
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .subj {
    grid-template-columns: 76px 1fr;
  }
  .two {
    grid-template-columns: 76px minmax(0, 1fr) 56px minmax(0, 1fr);
  }
  .dt {
    display: flex;
    gap: 6px;
  }
  .dt .input {
    flex: 1;
    min-width: 0;
  }
  .dt .tm {
    flex: 0 0 104px;
  }
  .pp {
    display: flex;
    gap: 10px;
    align-items: center;
  }
  .pp .select {
    flex: 1;
    min-width: 0;
  }
  .pct {
    display: flex;
    align-items: center;
    gap: 6px;
    white-space: nowrap;
  }
  .pct .input {
    width: 64px;
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
    min-height: 30px;
    padding: 3px 6px;
    border: 1px solid var(--input-border);
    border-bottom-color: var(--input-border-bottom);
    border-radius: var(--r);
    background: var(--bg-input);
  }
  .tags:focus-within {
    border-bottom: 2px solid var(--accent);
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    height: 22px;
    padding: 0 3px 0 9px;
    border-radius: 11px;
    background: var(--accent-soft);
    font-size: 12px;
  }
  .chip button {
    width: 18px;
    height: 18px;
    border: 0;
    border-radius: 50%;
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .chip button:hover {
    background: var(--hover);
  }
  .tinput {
    flex: 1;
    min-width: 60px;
    height: 22px;
    border: 0;
    outline: none;
    background: none;
  }
  .notes {
    flex: 1;
    min-height: 120px;
    margin-top: 6px;
    resize: none;
    line-height: 1.55;
  }
  /* Touch (styles/touch.css): 48px buttons, chips and fields, and text at phone sizes. */
  :global(:root.touch) .tools {
    flex-wrap: wrap;
    row-gap: 4px;
  }
  :global(:root.touch) .tb {
    min-width: 64px;
    height: 60px;
    padding: 6px 8px 0;
    font-size: 13px;
  }
  :global(:root.touch) .sep {
    height: 48px;
  }
  :global(:root.touch) .imp {
    flex-direction: row;
    gap: 4px;
  }
  :global(:root.touch) .ib {
    height: var(--touch-target);
    gap: 8px;
    padding: 0 12px 0 10px;
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .bar {
    min-height: var(--touch-target);
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .links {
    gap: 4px 18px;
    flex-wrap: wrap;
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .row label,
  :global(:root.touch) .pct span {
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .pct .input {
    width: 84px;
  }
  :global(:root.touch) .tags {
    min-height: calc(var(--touch-target) + 2px);
    gap: 6px;
    padding: 0 4px 0 8px;
  }
  :global(:root.touch) .chip {
    height: 34px;
    padding: 0 0 0 12px;
    border-radius: 17px;
    font-size: var(--touch-text-2);
  }
  :global(:root.touch) .chip button {
    width: var(--touch-target);
    height: var(--touch-target);
    margin: -7px -7px -7px -10px;
    background: none;
  }
  :global(:root.touch) .tinput {
    height: var(--touch-target);
    font-size: var(--touch-text);
  }
  /* Phone layout: one column, each label over its field. */
  :global(:root.phone) .tools {
    padding: 4px 8px;
  }
  :global(:root.phone) .tools .sep:last-of-type {
    display: none;
  }
  :global(:root.phone) .form {
    gap: 6px;
    padding: 10px 16px 16px;
  }
  :global(:root.phone) .row {
    grid-template-columns: minmax(0, 1fr);
    row-gap: 6px;
  }
  :global(:root.phone) .row > label {
    margin-top: 6px;
  }
</style>
