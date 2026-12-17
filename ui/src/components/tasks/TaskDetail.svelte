<script lang="ts">
  import { tasks, dueText, dueDays, priorityName, statusOf, STATUS } from "../../lib/tasks.svelte";
  import { localDay } from "../../lib/dav.svelte";
  import type { Task } from "../../lib/types-dav";
  import Icon from "../Icon.svelte";

  let { task }: { task: Task } = $props();

  const subtasks = $derived(tasks.all.filter((t) => t.parentUid === task.uid));
  const parent = $derived(task.parentUid ? tasks.all.find((t) => t.uid === task.parentUid) : null);
  const status = $derived(STATUS.find(([s]) => s === statusOf(task))?.[1] ?? "");
  const ro = $derived(tasks.isReadOnly(task.collectionId));

  const banner = $derived.by(() => {
    if (task.completed) {
      return task.completedAt
        ? `Completed on ${localDay(task.completedAt, false).toLocaleDateString("en-GB", { weekday: "short", day: "2-digit", month: "2-digit", year: "numeric" }).replace(",", "")}.`
        : "Completed.";
    }
    const n = dueDays(task);
    if (n == null) return "";
    if (n < 0) return `Overdue by ${-n} ${n === -1 ? "day" : "days"}.`;
    if (n === 0) return "Due today.";
    if (n === 1) return "Due tomorrow.";
    return `Due in ${n} days.`;
  });
  const late = $derived(!task.completed && (dueDays(task) ?? 0) < 0);
</script>

<aside class="detail" aria-label="Task details">
  {#if banner}<div class="banner" class:late>{banner}</div>{/if}
  <h2 class:done={task.completed}>{task.title}</h2>
  {#if parent}
    <button class="parent link-btn" onclick={() => (tasks.selectedId = parent.id)}><Icon name="subtask" size={12} /> Subtask of {parent.title}</button>
  {/if}
  <div class="kv">
    <span class="k">Due</span><span>{dueText(task)}</span>
    {#if task.start != null}<span class="k">Start</span><span>{dueText({ due: task.start, allDay: task.allDay })}</span>{/if}
    <span class="k">Status</span><span>{status}</span>
    <span class="k">Priority</span><span class="pr {priorityName(task.priority)}">{priorityName(task.priority) === "high" ? "High" : priorityName(task.priority) === "low" ? "Low" : "Normal"}</span>
    <span class="k">% Complete</span>
    <span class="pc"><span class="bar"><span style="width:{task.percent}%"></span></span>{task.percent}%</span>
    <span class="k">In Folder</span><span class="ls"><span class="sw" style="background:{tasks.listColor(task.collectionId)}"></span> {tasks.listName(task.collectionId)}</span>
    {#if task.tags.length}
      <span class="k">Tags</span><span class="tags">{#each task.tags as t}<span class="tag">{t}</span>{/each}</span>
    {/if}
  </div>

  {#if task.isRecurring}
    <div class="note"><Icon name="repeat" size={14} /> This task repeats. Marking it complete moves it on to its next date.</div>
  {/if}
  {#if task.linkedMessageId}
    <button class="linked" onclick={() => void tasks.openLinkedMessage(task)}>
      <Icon name="mail" size={15} />
      <span><b>Open the email</b><small>This task was made from a flagged message.</small></span>
    </button>
  {/if}

  <div class="acts">
    <button class="btn small" onclick={() => tasks.open(task.id)}><Icon name="drafts" size={13} /> {ro ? "Open" : "Edit"}</button>
    <button class="btn small" disabled={ro} onclick={() => tasks.toggleCompleted(task.id)}>
      <Icon name="complete" size={13} /> {task.completed ? "Mark Not Complete" : "Mark Complete"}
    </button>
  </div>

  {#if task.description.trim()}<p class="notes">{task.description}</p>{/if}

  {#if subtasks.length}
    <div class="subs">
      <div class="sh">Subtasks <span class="muted">{subtasks.filter((s) => s.completed).length} of {subtasks.length} done</span></div>
      {#each subtasks as s (s.id)}
        <div class="sub" class:done={s.completed}>
          <input type="checkbox" class="touch-tick" checked={s.completed} disabled={ro} aria-label="Complete {s.title}" onchange={(e) => void tasks.setCompleted(s.id!, e.currentTarget.checked)} />
          <button class="link-btn st" onclick={() => (tasks.selectedId = s.id)}>{s.title}</button>
          {#if s.due != null}<span class="sd">{dueText(s).slice(0, 9)}</span>{/if}
        </div>
      {/each}
    </div>
  {/if}
</aside>

<style>
  .detail {
    width: 340px;
    flex: none;
    border-left: 1px solid var(--border);
    padding: 18px 22px 24px;
    overflow: auto;
  }
  .banner {
    margin: 0 0 12px;
    padding: 5px 10px;
    border-radius: var(--r);
    background: var(--accent-soft);
    color: var(--fg-2);
    font-size: 12.5px;
  }
  .banner.late {
    background: var(--danger-bg);
    color: var(--danger);
  }
  h2 {
    margin: 0 0 6px;
    font-size: 18px;
    font-weight: 600;
    line-height: 1.3;
    user-select: text;
  }
  h2.done {
    text-decoration: line-through;
    color: var(--fg-3);
  }
  .parent {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 12px;
    margin-bottom: 4px;
  }
  .kv {
    display: grid;
    grid-template-columns: 92px 1fr;
    gap: 9px 10px;
    align-items: center;
    margin-top: 14px;
  }
  .k {
    color: var(--fg-3);
  }
  .pr.high {
    color: var(--danger);
    font-weight: 600;
  }
  .pc {
    display: flex;
    align-items: center;
    gap: 8px;
    font-variant-numeric: tabular-nums;
  }
  .bar {
    flex: 1;
    max-width: 140px;
    height: 6px;
    border-radius: var(--r-sm);
    background: var(--bg-sunken);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .ls {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .sw {
    width: 10px;
    height: 10px;
    border-radius: 2px;
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .tag {
    padding: 0 8px;
    height: 20px;
    line-height: 20px;
    border-radius: 10px;
    background: var(--bg-sunken);
    color: var(--fg-2);
    font-size: 11.5px;
  }
  .note {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    margin-top: 16px;
    color: var(--fg-3);
    font-size: 12.5px;
    line-height: 1.45;
  }
  .note :global(.icon) {
    margin-top: 1px;
    color: var(--accent-text);
  }
  .linked {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    width: 100%;
    margin-top: 16px;
    padding: 9px 12px;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--bg-pane);
    text-align: left;
    color: var(--fg);
  }
  .linked:hover {
    background: var(--hover);
    border-color: var(--border-strong);
  }
  .linked :global(.icon) {
    color: var(--accent-text);
    margin-top: 1px;
  }
  .linked span {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .linked b {
    color: var(--accent-text);
    font-weight: 600;
  }
  .linked small {
    color: var(--fg-3);
    font-size: 12px;
  }
  .acts {
    display: flex;
    gap: 6px;
    margin-top: 16px;
  }
  .acts :global(.icon) {
    color: var(--accent-text);
  }
  .notes {
    margin: 18px 0 0;
    padding-top: 14px;
    border-top: 1px solid var(--divider);
    line-height: 1.55;
    color: var(--fg-2);
    white-space: pre-wrap;
    user-select: text;
  }
  .subs {
    margin-top: 18px;
    padding-top: 12px;
    border-top: 1px solid var(--divider);
  }
  .sh {
    font-weight: 600;
    margin-bottom: 6px;
  }
  .sh .muted {
    font-weight: 400;
    font-size: 12px;
    margin-left: 6px;
  }
  .sub {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 4px 0;
  }
  .sub input {
    accent-color: var(--accent);
    width: 14px;
    height: 14px;
    margin: 0;
  }
  .st {
    flex: 1;
    min-width: 0;
    text-align: left;
    color: var(--fg);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .sub.done .st {
    text-decoration: line-through;
    color: var(--fg-4);
  }
  .sd {
    color: var(--fg-3);
    font-size: 12px;
  }

  /* Phone layout (styles/touch.css): phone-sized text. */
  :global(:root.phone) .banner {
    padding: 8px 12px;
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) h2 {
    font-size: 20px;
  }
  :global(:root.phone) .parent,
  :global(:root.phone) .note,
  :global(:root.phone) .linked small,
  :global(:root.phone) .sh .muted,
  :global(:root.phone) .sd {
    font-size: var(--touch-text-2);
  }
  :global(:root.phone) .kv {
    grid-template-columns: 104px 1fr;
    gap: 12px;
  }
  :global(:root.phone) .tags {
    gap: 6px;
  }
  :global(:root.phone) .tag {
    height: 24px;
    line-height: 24px;
    padding: 0 10px;
    border-radius: 12px;
    font-size: var(--touch-text-3);
  }
  :global(:root.phone) .linked {
    min-height: 56px;
    padding: 10px 14px;
  }
  :global(:root.phone) .acts {
    gap: 8px;
  }
  :global(:root.phone) .sub {
    gap: 4px;
    padding: 0;
  }
  :global(:root.phone) .sub input {
    margin-left: -13px;
  }
</style>
