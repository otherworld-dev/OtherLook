<script lang="ts">
  import { untrack } from "svelte";
  import * as dav from "../lib/api-dav";
  import { app } from "../lib/stores.svelte";
  import { allDayUnix, davState, localDay } from "../lib/dav.svelte";
  import { tasks, blankTask, bucketOf, followUpDue, listTasksIn } from "../lib/tasks.svelte";
  import type { EventOccurrence, Task } from "../lib/types-dav";
  import { errText } from "../lib/format";
  import Icon from "./Icon.svelte";
  import MiniMonth from "./MiniMonth.svelte";
  import { cal } from "./calendar/cal.svelte";
  import { allDayDate } from "./calendar/dates";

  davState.ensure();

  let events = $state.raw<EventOccurrence[] | null>(null);
  let due = $state.raw<Task[] | null>(null);
  let done = $state.raw<Set<number>>(new Set());
  let newTask = $state("");
  let adding = $state(false);

  const day0 = () => {
    const n = new Date();
    return new Date(n.getFullYear(), n.getMonth(), n.getDate());
  };
  const plus = (d: Date, n: number) => new Date(d.getFullYear(), d.getMonth(), d.getDate() + n);

  async function loadEvents() {
    const from = day0();
    try {
      // Until the calendar lands this may fail; the section just shows nothing coming up.
      const list = await dav.listEvents(Math.floor(Date.now() / 1000) - 3600, Math.floor(plus(from, 7).getTime() / 1000));
      const now = Date.now() / 1000;
      // All-day events end at midnight UTC of the day after; compare their last local day
      // with today, or yesterday's would show as today just after midnight in zones east of UTC.
      const today = from.getTime();
      events = list
        .filter((e) => davState.byId.get(e.collectionId)?.visible !== false)
        .filter((e) => (e.allDay ? localDay(Math.max(e.end, e.start + 86400), true).getTime() > today : e.end > now))
        .sort((a, b) => a.start - b.start || Number(b.allDay) - Number(a.allDay));
    } catch {
      events = [];
    }
  }

  async function loadTasks() {
    // Everything due by the end of next week, overdue included.
    const t0 = day0();
    const endNext = plus(t0, 7 - ((t0.getDay() + 6) % 7) + 7);
    try {
      const shown = davState.taskLists.filter((l) => davState.tasksShown(l)).map((l) => l.id);
      const list = await listTasksIn(shown, { includeCompleted: false, dueBefore: allDayUnix(endNext) });
      due = list.sort((a, b) => (a.due ?? 0) - (b.due ?? 0) || (a.priority || 5) - (b.priority || 5));
      done = new Set();
    } catch {
      due = [];
    }
  }

  $effect(() => {
    void davState.rev;
    void davState.collections;
    void app.settings["tasks.hiddenLists"];
    untrack(() => {
      void loadEvents();
      void loadTasks();
    });
  });

  const DAY_LABEL = new Intl.DateTimeFormat("en-GB", { weekday: "long", day: "numeric", month: "long" });
  const TIME = new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit" });

  function dayLabel(d: Date) {
    const n = Math.round((d.getTime() - day0().getTime()) / 86400_000);
    if (n <= 0) return "Today";
    if (n === 1) return "Tomorrow";
    return DAY_LABEL.format(d);
  }

  /** Like Outlook, only the next few appointments; the rest are a click away. */
  const SHOW = 5;
  const more = $derived(Math.max(0, (events?.length ?? 0) - SHOW));
  const eventDays = $derived.by(() => {
    const out: { label: string; items: EventOccurrence[] }[] = [];
    for (const e of (events ?? []).slice(0, SHOW)) {
      const d = localDay(Math.max(e.start, e.allDay ? 0 : Math.floor(Date.now() / 1000)), e.allDay);
      const label = dayLabel(e.allDay && e.start < allDayUnix(day0()) ? day0() : d);
      const last = out[out.length - 1];
      if (last?.label === label) last.items.push(e);
      else out.push({ label, items: [e] });
    }
    return out;
  });
  const highlight = $derived(
    (events ?? []).map((e) => {
      const d = localDay(e.start, e.allDay);
      return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
    }),
  );

  const TASK_LABEL: Record<string, string> = {
    overdue: "Overdue",
    today: "Today",
    tomorrow: "Tomorrow",
    thisWeek: "This Week",
    nextWeek: "Next Week",
  };
  const taskGroups = $derived.by(() => {
    const out: { key: string; label: string; items: Task[] }[] = [];
    for (const t of due ?? []) {
      const b = bucketOf({ ...t, completed: false });
      const last = out[out.length - 1];
      if (last?.key === b) last.items.push(t);
      else out.push({ key: b, label: TASK_LABEL[b] ?? "Later", items: [t] });
    }
    return out;
  });

  async function complete(t: Task, on: boolean) {
    done = new Set(on ? [...done, t.id!] : [...done].filter((x) => x !== t.id));
    try {
      await dav.setTaskCompleted(t.id!, on);
      davState.touched();
    } catch (e) {
      done = new Set([...done].filter((x) => x !== t.id));
      app.notify(`Couldn't update the task: ${errText(e)}`);
    }
  }

  async function add() {
    const title = newTask.trim();
    if (!title || adding) return;
    const list = tasks.defaultList();
    if (list == null) {
      app.dialog = { kind: "nextcloud" };
      return;
    }
    adding = true;
    try {
      await dav.saveTask({ ...blankTask(list), title, due: followUpDue("today") });
      newTask = "";
      davState.touched();
    } catch (e) {
      app.notify(`Couldn't add the task: ${errText(e)}`);
    } finally {
      adding = false;
    }
  }

  /** Goes to the appointment's day in the Calendar, in the view the user has. */
  function openEvent(e: EventOccurrence) {
    app.section = "calendar";
    cal.goTo(e.allDay ? allDayDate(e.start) : new Date(e.start * 1000));
    cal.scrollTick++;
  }

  function timeText(e: EventOccurrence) {
    if (e.allDay) return "All day";
    return `${TIME.format(e.start * 1000)}–${TIME.format(e.end * 1000)}`;
  }
</script>

<aside class="todo" aria-label="To-Do Bar">
  <div class="top">
    <span>To-Do Bar</span>
    <button title="Close the To-Do Bar" onclick={() => app.setSetting("view.todoBar", "false")}><Icon name="close" size={13} /></button>
  </div>
  <MiniMonth {highlight} onpick={() => (app.section = "calendar")} />

  <div class="sec">
    <div class="h">Upcoming</div>
    {#if events === null}
      <p class="none"><span class="spinner"></span></p>
    {:else if !davState.accounts.length}
      <p class="none">Add a Nextcloud account to see your appointments. <button class="link-btn" onclick={() => (app.dialog = { kind: "nextcloud" })}>Add one…</button></p>
    {:else}
      {#each eventDays as d (d.label)}
        <div class="day">{d.label}</div>
        {#each d.items as e (`${e.eventId}-${e.recurrenceId ?? ""}-${e.start}`)}
          <button class="ev" onclick={() => openEvent(e)} title="Show in Calendar">
            <span class="bar" style="background:{e.color ?? davState.byId.get(e.collectionId)?.color ?? 'var(--accent)'}"></span>
            <span class="et">
              <span class="en">{e.title || "(no title)"}</span>
              <span class="em">{timeText(e)}{e.location ? ` · ${e.location}` : ""}</span>
            </span>
            {#if e.isRecurring}<Icon name="repeat" size={12} />{/if}
          </button>
        {/each}
      {:else}
        <p class="none">No appointments in the next 7 days.</p>
      {/each}
      {#if more}
        <button class="link-btn more" onclick={() => (app.section = "calendar")}>{more} more in the next 7 days…</button>
      {/if}
    {/if}
  </div>

  <div class="sec tasks">
    <div class="h">Tasks</div>
    {#if davState.accounts.length}
      <input
        class="add"
        bind:value={newTask}
        placeholder="Type a new task"
        aria-label="Type a new task"
        disabled={adding}
        onkeydown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            void add();
          } else if (e.key === "Escape") newTask = "";
        }}
      />
    {/if}
    {#if due === null}
      <p class="none"><span class="spinner"></span></p>
    {:else if !davState.accounts.length}
      <p class="none">Tasks from Nextcloud show here once you've added an account.</p>
    {:else}
      {#each taskGroups as g (g.key)}
        <div class="day" class:late={g.key === "overdue"}>{g.label}</div>
        {#each g.items as t (t.id)}
          <div class="tk" class:done={done.has(t.id!)}>
            <input
              type="checkbox"
              checked={done.has(t.id!)}
              aria-label="Complete {t.title}"
              disabled={davState.byId.get(t.collectionId)?.readOnly}
              onchange={(e) => void complete(t, e.currentTarget.checked)}
            />
            <button class="tt" onclick={() => tasks.openTask(t)} title="Open the task">
              {#if t.priority >= 1 && t.priority <= 4}<span class="hi">!</span>{/if}
              <span class="ttl">{t.title}</span>
            </button>
            <span class="flag" style="opacity:{g.key === 'overdue' || g.key === 'today' ? 1 : 0.55}"><Icon name="flagFilled" size={12} /></span>
          </div>
        {/each}
      {:else}
        <p class="none">Nothing due before the end of next week.</p>
      {/each}
    {/if}
  </div>
</aside>

<style>
  .todo {
    height: 100%;
    display: flex;
    flex-direction: column;
    background: var(--bg-pane);
    overflow-y: auto;
  }
  .top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    height: 34px;
    padding: 0 6px 0 12px;
    font-weight: 600;
    color: var(--fg-2);
  }
  .top button {
    width: 24px;
    height: 24px;
    border: 0;
    border-radius: var(--r);
    background: none;
    color: var(--fg-3);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .top button:hover {
    background: var(--hover);
  }
  .sec {
    border-top: 1px solid var(--divider);
    padding: 10px 10px 12px;
  }
  .h {
    font-weight: 600;
    font-size: 12.5px;
    color: var(--fg-2);
    margin: 0 2px 6px;
  }
  .none {
    margin: 2px 2px 0;
    color: var(--fg-4);
    font-size: 12.5px;
    line-height: 1.45;
  }
  .none .spinner {
    display: inline-block;
    width: 12px;
    height: 12px;
    border-width: 1.5px;
  }
  .day {
    margin: 8px 2px 3px;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--accent-text);
  }
  .day:first-of-type {
    margin-top: 2px;
  }
  .day.late {
    color: var(--danger);
  }
  .ev {
    display: flex;
    align-items: stretch;
    gap: 8px;
    width: 100%;
    padding: 4px 4px 4px 2px;
    border: 0;
    border-radius: var(--r);
    background: none;
    text-align: left;
    color: var(--fg);
  }
  .ev:hover {
    background: var(--hover);
  }
  .ev > :global(.icon) {
    align-self: center;
    color: var(--fg-4);
  }
  .bar {
    width: 3px;
    flex: none;
    border-radius: 2px;
  }
  .et {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .en {
    font-size: 12.5px;
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .em {
    font-size: 11.5px;
    color: var(--fg-3);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .more {
    margin: 6px 2px 0;
    font-size: 12px;
  }
  .add {
    width: 100%;
    height: 28px;
    margin-bottom: 4px;
    padding: 0 8px;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    background: var(--bg-input);
    outline: none;
    font-size: 12.5px;
  }
  .add::placeholder {
    color: var(--fg-4);
  }
  .add:focus {
    border-color: var(--accent);
  }
  .tk {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 26px;
    padding: 0 2px;
    border-radius: var(--r);
  }
  .tk:hover {
    background: var(--hover);
  }
  .tk input {
    accent-color: var(--accent);
    width: 14px;
    height: 14px;
    margin: 0 2px 0 0;
    flex: none;
  }
  .tt {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 0;
    border: 0;
    background: none;
    text-align: left;
    color: var(--fg);
    font-size: 12.5px;
  }
  .ttl {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .done .ttl {
    text-decoration: line-through;
    color: var(--fg-4);
  }
  .hi {
    color: var(--danger);
    font-weight: 800;
  }
  .tk:hover .hi {
    color: var(--danger-sel);
  }
  .flag {
    display: flex;
    color: var(--flag);
    flex: none;
  }
</style>
