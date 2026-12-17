<script lang="ts">
  // Mock-only test page for InvitationBar (?section=calendar&harness=invitation), laid out like
  // the reading pane. The ids are the mock invitations in mock-dav-calendar.ts.
  import Icon from "../Icon.svelte";
  import InvitationBar from "./InvitationBar.svelte";
  import ReplyBar from "./ReplyBar.svelte";

  const SAMPLES = [
    { id: 900001, from: "Casey Demo", email: "casey@demo.example.com", subject: "Design review: sample calendar" },
    { id: 900002, from: "Jordan Placeholder", email: "jordan@placeholder.example.com", subject: "Steering group: sample agenda" },
    { id: 900003, from: "Quinn Fixture", email: "quinn@fixture.example.com", subject: "Cancelled: Budget check-in" },
    { id: 900004, from: "Example School Office", email: "office@example.com", subject: "Department seminar: sample topic" },
  ];
  /** Responses to the mock meeting the user organises (fictional people). */
  const REPLIES = [
    { id: 900005, from: "Drew Example", email: "drew@example.org", subject: "Accepted: Sample project meeting" },
    { id: 900006, from: "Spoofer Example", email: "spoofer@example.net", subject: "Declined: Sample project meeting" },
  ];
  const close = () => {
    const u = new URL(location.href);
    u.searchParams.delete("harness");
    location.href = u.toString();
  };
</script>

<div class="harness">
  <div class="top">
    <strong>InvitationBar test harness</strong>
    <span class="muted">Mock invitations 900001–900004, responses 900005–900006</span>
    <span class="grow"></span>
    <button class="btn small" onclick={close}><Icon name="close" size={12} />Close</button>
  </div>
  <div class="list">
    {#each SAMPLES as s (s.id)}
      <article>
        <header>
          <span class="avatar" style="width:36px;height:36px;background:#4459c9">{s.from.split(" ").map((p) => p[0]).join("")}</span>
          <div>
            <div class="from">{s.from} <span class="muted">&lt;{s.email}&gt;</span></div>
            <div class="subj">{s.subject}</div>
          </div>
        </header>
        <InvitationBar messageId={s.id} />
      </article>
    {/each}
    {#each REPLIES as s (s.id)}
      <article data-reply={s.id}>
        <header>
          <span class="avatar" style="width:36px;height:36px;background:#6a4fb3">{s.from.split(" ").map((p) => p[0]).join("")}</span>
          <div>
            <div class="from">{s.from} <span class="muted">&lt;{s.email}&gt;</span></div>
            <div class="subj">{s.subject}</div>
          </div>
        </header>
        <ReplyBar messageId={s.id} />
      </article>
    {/each}
  </div>
</div>

<style>
  .harness {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }
  .top {
    flex: none;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 16px;
    border-bottom: 1px solid var(--border);
  }
  .grow {
    flex: 1;
  }
  .list {
    flex: 1;
    overflow: auto;
    padding: 16px 24px;
    display: flex;
    flex-direction: column;
    gap: 22px;
    max-width: 820px;
  }
  header {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-bottom: 10px;
  }
  .from {
    font-size: 14px;
  }
  .subj {
    font-size: 17px;
    font-weight: 600;
  }
</style>
