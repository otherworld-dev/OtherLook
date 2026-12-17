<script lang="ts">
  import { app, folderIcon, folderName, type MenuItem } from "../lib/stores.svelte";
  import { folderEditable } from "../lib/foldertree";
  import { people } from "../lib/people.svelte";
  import { tasks, type FollowUp } from "../lib/tasks.svelte";
  import { followUpItems, linkedTaskFor, openTaskItem } from "../lib/followup";
  import { cal } from "./calendar/cal.svelte";
  import Icon from "./Icon.svelte";
  import { LOOKS } from "../lib/look";

  interface Btn {
    id: string;
    icon: string;
    label: string;
    title?: string;
    big?: boolean;
    menu?: boolean;
    disabled?: boolean;
    pressed?: boolean;
    /** Show as a radio/checkbox style toggle in a stack. */
    toggle?: boolean;
    action: (el: HTMLElement) => void;
  }
  type Item = Btn | { stack: Btn[] } | { search: true };
  interface Group {
    name: string;
    items: Item[];
  }

  type Tab = "home" | "sendReceive" | "folder" | "view";
  let tab = $state<Tab>("home");
  let peopleQuery = $state("");

  const slim = $derived(app.ribbonMode === "slim");
  const tabs = $derived<[Tab, string][]>(
    app.section === "mail"
      ? [
          ["home", "Home"],
          ["sendReceive", "Send / Receive"],
          ["folder", "Folder"],
          ["view", "View"],
        ]
      : [
          ["home", "Home"],
          ["view", "View"],
        ],
  );

  $effect(() => {
    if (!tabs.some(([t]) => t === tab)) tab = "home";
  });

  const none = $derived(app.focusId == null);
  const noSel = $derived(app.selection.size === 0);
  const inJunk = $derived(app.currentFolder?.role === "junk");
  const inDrafts = $derived(app.currentFolder?.role === "drafts");
  /** The selected folder, if it can be renamed or deleted (not INBOX or a special folder). */
  const editableFolder = $derived(app.currentFolder && folderEditable(app.currentFolder) ? app.currentFolder : null);

  function soon(what: string) {
    app.notify(`${what} arrives with Nextcloud sync in a coming update.`, "info");
  }

  function newItemsMenu(el: HTMLElement) {
    app.openMenuAt(el, [
      { label: "E-mail Message", icon: "mail", shortcut: "Ctrl+N", action: () => app.newMail() },
      { separator: true },
      { label: "Appointment", icon: "calendar", action: () => (app.section = "calendar") },
      { label: "Contact", icon: "person", action: () => people.newContact() },
      { label: "Task", icon: "tasks", action: () => tasks.newTask() },
    ]);
  }

  function moveMenu(el: HTMLElement) {
    const ids = app.effectiveIds();
    const acc = app.focused?.accountId ?? app.currentAccountId;
    const items: MenuItem[] = app.folderMenuItems((f) => app.moveIds(ids, f.id), acc);
    const std = app.folders.filter((f) => f.accountId === acc && f.id !== app.folderSel && (f.role === "archive" || f.role === null));
    for (const f of std.slice(0, 6)) {
      if (app.recentMoves.includes(f.id)) continue;
      items.push({ label: folderName(f), icon: folderIcon(f), action: () => app.moveIds(ids, f.id) });
    }
    items.push({ separator: true }, { label: "Other Folder…", icon: "move", shortcut: "Ctrl+Shift+V", action: () => (app.dialog = { kind: "move", ids }) });
    app.openMenuAt(el, items, 220);
  }

  function snoozeMenu(el: HTMLElement) {
    const ids = app.effectiveIds();
    const items: MenuItem[] = [];
    if (ids.length && ids.every((id) => app.snoozedUntil(id) != null)) {
      items.push({ label: "Unsnooze", icon: "inbox", action: () => app.unsnoozeIds(ids) }, { separator: true });
    }
    items.push(...app.snoozeMenuItems(ids));
    app.openMenuAt(el, items, 240);
  }

  function readingPaneMenu(el: HTMLElement) {
    const set = (v: string) => app.setSetting("view.readingPane", v);
    app.openMenuAt(el, [
      { label: "Right", icon: "paneRight", checked: app.readingPane === "right", action: () => set("right") },
      { label: "Bottom", icon: "paneBottom", checked: app.readingPane === "bottom", action: () => set("bottom") },
      { label: "Off", icon: "paneOff", checked: app.readingPane === "off", action: () => set("off") },
    ]);
  }

  function folderPaneMenu(el: HTMLElement) {
    app.openMenuAt(el, [
      { label: "Normal", checked: !app.folderPaneCollapsed, action: () => app.setSetting("folderPane.collapsed", "false") },
      { label: "Minimised", checked: app.folderPaneCollapsed, action: () => app.setSetting("folderPane.collapsed", "true") },
    ]);
  }

  function themeMenu(el: HTMLElement) {
    const set = (v: string) => app.setSetting("view.theme", v);
    app.openMenuAt(el, [
      { label: "Light", checked: app.theme === "light", action: () => set("light") },
      { label: "Dark", checked: app.theme === "dark", action: () => set("dark") },
      { label: "Use system setting", checked: app.theme === "system", action: () => set("system") },
    ]);
  }

  function lookMenu(el: HTMLElement) {
    app.openMenuAt(
      el,
      LOOKS.map((l) => ({ label: l.name, checked: app.look === l.id, action: () => app.setSetting("view.look", l.id) })),
    );
  }

  function accountSyncMenu(el: HTMLElement) {
    app.openMenuAt(
      el,
      app.accounts.map((a) => ({ label: a.name, icon: "sync", action: () => app.syncNow(a.id) })),
    );
  }

  const homeMail = $derived<Group[]>([
    {
      name: "New",
      items: [
        { id: "newEmail", icon: "mailNew", label: "New Email", title: "New Email (Ctrl+N)", big: true, action: () => app.newMail() },
        { id: "newItems", icon: "newItems", label: "New Items", big: true, menu: true, action: newItemsMenu },
      ],
    },
    {
      name: "Delete",
      items: [
        { id: "delete", icon: "delete", label: "Delete", title: "Delete (Delete)", big: true, disabled: noSel, action: () => app.deleteIds(app.effectiveIds()) },
        { id: "archive", icon: "archive", label: "Archive", title: "Archive (Backspace)", big: true, disabled: noSel, action: () => app.archiveIds(app.effectiveIds()) },
        {
          id: "junk",
          icon: inJunk ? "notJunk" : "junk",
          label: inJunk ? "Not Junk" : "Junk",
          title: inJunk ? "Move back to the Inbox" : "Move to Junk Email",
          big: true,
          disabled: noSel,
          action: () => app.junkSelection(),
        },
      ],
    },
    {
      name: "Respond",
      items: [
        { id: "reply", icon: "reply", label: "Reply", title: "Reply (Ctrl+R)", big: true, disabled: none || inDrafts, action: () => app.reply(false) },
        { id: "replyAll", icon: "replyAll", label: "Reply All", title: "Reply All (Ctrl+Shift+R)", big: true, disabled: none || inDrafts, action: () => app.reply(true) },
        { id: "forward", icon: "forward", label: "Forward", title: "Forward (Ctrl+F)", big: true, disabled: none || inDrafts, action: () => app.forward() },
      ],
    },
    {
      name: "Move",
      items: [{ id: "move", icon: "move", label: "Move", title: "Move to a folder (Ctrl+Shift+V)", big: true, menu: true, disabled: noSel, action: moveMenu }],
    },
    {
      name: "Snooze",
      items: [
        {
          id: "snooze",
          icon: "snooze",
          label: "Snooze",
          title: "Put messages away until later; they come back to the Inbox unread",
          big: true,
          menu: true,
          disabled: noSel || inDrafts,
          action: snoozeMenu,
        },
      ],
    },
    {
      name: "Tags",
      items: [
        {
          stack: [
            { id: "unread", icon: "unread", label: "Unread/Read", title: "Mark as read (Ctrl+Q) or unread (Ctrl+U)", disabled: noSel, action: () => app.toggleReadSelection() },
            { id: "flag", icon: "flag", label: "Follow Up", title: "Flag or add as a task", menu: true, disabled: noSel, action: mailFollowUpMenu },
          ],
        },
      ],
    },
    { name: "Find", items: [{ search: true }] },
    {
      name: "Send/Receive",
      items: [{ id: "sendReceive", icon: "sendReceive", label: "Send/Receive All Folders", title: "Send/Receive All Folders (F9)", big: true, action: () => app.syncNow(null) }],
    },
  ]);

  const visibleHome = $derived(
    homeMail
      .map((g) => ({
        ...g,
        items: g.items
          .map((it) => ("stack" in it ? { stack: it.stack.filter((b) => !app.ribbonHidden.includes(b.id)) } : it))
          .filter((it) => {
            if ("search" in it) return !app.ribbonHidden.includes("findPeople");
            if ("stack" in it) return it.stack.length > 0;
            return !app.ribbonHidden.includes(it.id);
          }),
      }))
      .filter((g) => g.items.length > 0),
  );

  const sendReceive = $derived<Group[]>([
    {
      name: "Send & Receive",
      items: [
        { id: "srAll", icon: "sendReceive", label: "Send/Receive All Folders", title: "F9", big: true, action: () => app.syncNow(null) },
        {
          id: "srFolder",
          icon: "sync",
          label: "Update Folder",
          big: true,
          disabled: app.currentAccountId == null,
          action: () => app.syncNow(app.currentAccountId),
        },
        { id: "srAccount", icon: "account", label: "Send/Receive Account", big: true, menu: true, disabled: !app.accounts.length, action: accountSyncMenu },
      ],
    },
  ]);

  const folderTab = $derived<Group[]>([
    {
      name: "New",
      items: [
        {
          id: "newFolder",
          icon: "folderNew",
          label: "New Folder",
          title: "New Folder (Ctrl+Shift+E)",
          big: true,
          disabled: !app.accounts.length,
          action: () => app.newFolder(),
        },
      ],
    },
    {
      name: "Actions",
      items: [
        {
          id: "renameFolder",
          icon: "folderRename",
          label: "Rename Folder",
          big: true,
          disabled: !editableFolder,
          action: () => editableFolder && app.startRename(editableFolder),
        },
        {
          id: "deleteFolder",
          icon: "folderDelete",
          label: "Delete Folder",
          big: true,
          disabled: !editableFolder,
          action: () => editableFolder && app.confirmDeleteFolder(editableFolder),
        },
      ],
    },
    {
      name: "Clean Up",
      items: [
        {
          id: "markAll",
          icon: "markAllRead",
          label: "Mark All as Read",
          big: true,
          disabled: typeof app.folderSel !== "number",
          action: () => typeof app.folderSel === "number" && app.markFolderRead(app.folderSel),
        },
      ],
    },
    {
      name: "Favourites",
      items: [
        {
          id: "fav",
          icon: "star",
          label: "Show in Favourites",
          big: true,
          pressed: typeof app.folderSel === "number" && app.favourites.includes(app.folderSel),
          disabled: typeof app.folderSel !== "number",
          action: () => typeof app.folderSel === "number" && app.toggleFavourite(app.folderSel),
        },
      ],
    },
    {
      name: "Sync",
      items: [{ id: "update", icon: "sync", label: "Update Folder", big: true, disabled: app.currentAccountId == null, action: () => app.syncNow(app.currentAccountId) }],
    },
  ]);

  const viewCommon = $derived<Group[]>([
    {
      name: "Appearance",
      items: [
        { id: "look", icon: "look", label: "Look", big: true, menu: true, action: lookMenu },
        { id: "theme", icon: "theme", label: "Theme", big: true, menu: true, action: themeMenu },
      ],
    },
    {
      name: "Ribbon",
      items: [
        {
          stack: [
            { id: "ribFull", icon: "ribbon", label: "Full ribbon", toggle: true, pressed: !slim, action: () => app.setSetting("ribbon.mode", "full") },
            { id: "ribSlim", icon: "density", label: "Slim ribbon", toggle: true, pressed: slim, action: () => app.setSetting("ribbon.mode", "slim") },
          ],
        },
      ],
    },
  ]);

  const viewMail = $derived<Group[]>([
    {
      name: "Messages",
      items: [
        {
          id: "conv",
          icon: "conversations",
          label: "Show as Conversations",
          big: true,
          pressed: app.conversations,
          action: () => app.setConversations(!app.conversations),
        },
      ],
    },
    {
      name: "Arrangement",
      items: [
        {
          stack: [
            { id: "arDate", icon: "calendar", label: "Date", toggle: true, pressed: app.arrange === "date", action: () => app.setArrange("date") },
            { id: "arFrom", icon: "person", label: "From", toggle: true, pressed: app.arrange === "from", action: () => app.setArrange("from") },
            { id: "arSize", icon: "arrange", label: "Size", toggle: true, pressed: app.arrange === "size", action: () => app.setArrange("size") },
          ],
        },
        {
          stack: [
            {
              id: "rev",
              icon: "reverse",
              label: "Reverse Sort",
              toggle: true,
              pressed: app.reverse,
              disabled: app.arrange !== "date",
              action: () => app.setReverse(!app.reverse),
            },
          ],
        },
      ],
    },
    {
      name: "Layout",
      items: [
        { id: "folderPane", icon: "folderPane", label: "Folder Pane", big: true, menu: true, action: folderPaneMenu },
        { id: "readingPane", icon: app.readingPane === "bottom" ? "paneBottom" : app.readingPane === "off" ? "paneOff" : "paneRight", label: "Reading Pane", big: true, menu: true, action: readingPaneMenu },
        { id: "todo", icon: "todo", label: "To-Do Bar", big: true, pressed: app.todoBar, action: () => app.toggleSetting("view.todoBar") },
      ],
    },
    {
      name: "Density",
      items: [
        {
          stack: [
            { id: "compact", icon: "density", label: "Compact", toggle: true, pressed: app.density === "compact", action: () => app.setSetting("view.density", "compact") },
            { id: "comfortable", icon: "list", label: "Comfortable", toggle: true, pressed: app.density === "comfortable", action: () => app.setSetting("view.density", "comfortable") },
          ],
        },
      ],
    },
    {
      name: "Mailbox",
      items: [
        { id: "unified", icon: "unified", label: "Unified Inbox", big: true, pressed: app.unifiedInbox, action: () => app.setUnified(!app.unifiedInbox) },
      ],
    },
    ...viewCommon,
  ]);

  const homeCalendar = $derived<Group[]>([
    {
      name: "New",
      items: [
        { id: "newAppt", icon: "calendar", label: "New Appointment", title: "New Appointment (Ctrl+N)", big: true, action: () => cal.newAppointment() },
        { id: "newMeeting", icon: "meeting", label: "New Meeting", title: "New Meeting: invite people by email", big: true, action: () => cal.newMeeting() },
      ],
    },
    {
      name: "Go To",
      items: [
        { id: "today", icon: "today", label: "Today", title: "Go to today (T)", big: true, action: () => cal.goToday() },
        { id: "next7", icon: "week", label: "Next 7 Days", big: true, pressed: app.calView === "week" && !!cal.floatStart, action: () => cal.next7Days() },
      ],
    },
    {
      name: "Arrange",
      items: [
        { id: "calDay", icon: "day", label: "Day", title: "Day (Ctrl+Alt+1)", big: true, pressed: app.calView === "day", action: () => cal.setView("day") },
        { id: "calWork", icon: "week", label: "Work Week", title: "Work Week (Ctrl+Alt+2)", big: true, pressed: app.calView === "workweek", action: () => cal.setView("workweek") },
        { id: "calWeek", icon: "week", label: "Week", title: "Week (Ctrl+Alt+3)", big: true, pressed: app.calView === "week" && !cal.floatStart, action: () => cal.setView("week") },
        { id: "calMonth", icon: "month", label: "Month", title: "Month (Ctrl+Alt+4)", big: true, pressed: app.calView === "month", action: () => cal.setView("month") },
      ],
    },
    { name: "Find", items: [{ search: true }] },
  ]);

  function timeScaleMenu(el: HTMLElement) {
    app.openMenuAt(
      el,
      ([60, 30, 15] as const).map((n) => ({ label: `${n} Minutes`, checked: cal.scale === n, action: () => cal.setScale(n) })),
    );
  }

  function workHoursMenu(el: HTMLElement) {
    const hm = (m: number) => `${String(Math.floor(m / 60)).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;
    const range = (a: number, b: number) => Array.from({ length: (b - a) / 30 + 1 }, (_, i) => a + i * 30);
    app.openMenuAt(
      el,
      [
        { label: "Start of the working day", disabled: true },
        ...range(6 * 60, 10 * 60)
          .filter((m) => m < cal.workEnd)
          .map((m) => ({ label: hm(m), indent: 1, checked: cal.workStart === m, action: () => cal.setWorkHours(hm(m), null) })),
        { separator: true },
        { label: "End of the working day", disabled: true },
        ...range(15 * 60, 20 * 60)
          .filter((m) => m > cal.workStart)
          .map((m) => ({ label: hm(m), indent: 1, checked: cal.workEnd === m, action: () => cal.setWorkHours(null, hm(m)) })),
      ],
      230,
    );
  }

  const viewCalendar = $derived<Group[]>([
    {
      name: "Arrangement",
      items: [
        {
          stack: [
            { id: "cvDay", icon: "day", label: "Day", toggle: true, pressed: app.calView === "day", action: () => cal.setView("day") },
            { id: "cvWork", icon: "week", label: "Work Week", toggle: true, pressed: app.calView === "workweek", action: () => cal.setView("workweek") },
          ],
        },
        {
          stack: [
            { id: "cvWeek", icon: "week", label: "Week", toggle: true, pressed: app.calView === "week", action: () => cal.setView("week") },
            { id: "cvMonth", icon: "month", label: "Month", toggle: true, pressed: app.calView === "month", action: () => cal.setView("month") },
          ],
        },
      ],
    },
    {
      name: "Time Scale",
      items: [{ id: "timeScale", icon: "density", label: `${cal.scale} Minutes`, title: "Time Scale", big: true, menu: true, action: timeScaleMenu }],
    },
    {
      name: "Working Hours",
      items: [
        {
          id: "workHours",
          icon: "today",
          label: `${app.settings["calendar.workStart"] ?? "08:00"} – ${app.settings["calendar.workEnd"] ?? "17:30"}`,
          title: "Working hours",
          big: true,
          menu: true,
          action: workHoursMenu,
        },
      ],
    },
    ...viewCommon,
  ]);

  const contactRo = $derived(!people.current || people.isReadOnly(people.current.collectionId));

  const homePeople = $derived<Group[]>([
    {
      name: "New",
      items: [
        { id: "newContact", icon: "personAdd", label: "New Contact", title: "New Contact (Ctrl+N)", big: true, action: () => people.newContact() },
        { id: "pNewGroup", icon: "people", label: "New Contact Group", title: "New Contact Group: name it, then add members", big: true, action: () => people.newGroup() },
      ],
    },
    {
      name: "Delete",
      items: [{ id: "pDelete", icon: "delete", label: "Delete", title: "Delete (Delete)", big: true, disabled: contactRo, action: () => people.confirmDelete() }],
    },
    {
      name: "Communicate",
      items: [
        { id: "pEmail", icon: "mailNew", label: "Email", big: true, disabled: !people.current?.email, action: () => people.emailSelected() },
        {
          id: "pEmailGroup",
          icon: "mailNew",
          label: "Email Group",
          title: people.group ? `Email everyone in ${people.group}` : "Choose a group on the left first",
          disabled: !people.group,
          action: () => people.group && people.emailGroup(people.group),
        },
        {
          id: "pMeeting",
          icon: "meeting",
          label: "Meeting",
          title: "New meeting with this contact",
          big: true,
          disabled: !people.current?.email,
          action: () => {
            const c = people.current;
            if (c?.email) cal.newMeeting([{ name: c.displayName, email: c.email }]);
          },
        },
      ],
    },
    {
      name: "Current View",
      items: [
        { id: "pvPeople", icon: "person", label: "People", big: true, pressed: people.view === "people", action: () => people.setView("people") },
        { id: "pvCard", icon: "card", label: "Business Card", big: true, pressed: people.view === "card", action: () => people.setView("card") },
        { id: "pvList", icon: "list", label: "List", big: true, pressed: people.view === "list", action: () => people.setView("list") },
      ],
    },
    {
      name: "Actions",
      items: [{ id: "pEdit", icon: "drafts", label: "Edit Contact", title: "Edit Contact (Enter)", big: true, disabled: contactRo, action: () => void people.edit() }],
    },
    { name: "Find", items: [{ search: true }] },
  ]);

  const taskRo = $derived(!tasks.current || tasks.isReadOnly(tasks.current.collectionId));

  /** Mail's Follow Up: a flag that also adds the email to the To-Do List, or just the flag. */
  async function mailFollowUpMenu(el: HTMLElement) {
    const ids = app.effectiveIds();
    const anyUnflagged = app.shown.some((m) => ids.includes(m.id) && !m.isFlagged);
    // An email that's already a task opens that task instead of adding another.
    const linked = await linkedTaskFor(ids);
    app.openMenuAt(el, [
      ...(linked ? [openTaskItem(linked)] : followUpItems(ids)),
      { separator: true },
      anyUnflagged
        ? { label: "Flag Message", icon: "flag", shortcut: "Insert", action: () => app.setFlag(ids, true) }
        : { label: "Clear Flag", icon: "flag", shortcut: "Insert", action: () => app.setFlag(ids, false) },
    ], 200);
  }

  function followUpMenu(el: HTMLElement) {
    const id = tasks.selectedId;
    const f = (label: string, v: FollowUp): MenuItem => ({ label, icon: "flag", action: () => tasks.followUp(v, id) });
    app.openMenuAt(el, [
      f("Today", "today"),
      f("Tomorrow", "tomorrow"),
      f("This Week", "thisWeek"),
      f("Next Week", "nextWeek"),
      f("No Date", "none"),
      { label: "Custom…", icon: "calendar", action: () => id != null && (tasks.customFor = [id]) },
      { separator: true },
      { label: "Mark Complete", icon: "complete", shortcut: "Insert", disabled: !!tasks.current?.completed, action: () => tasks.markComplete(id) },
    ]);
  }

  const homeTasks = $derived<Group[]>([
    {
      name: "New",
      items: [
        { id: "newTask", icon: "tasks", label: "New Task", title: "New Task (Ctrl+N)", big: true, action: () => tasks.newTask() },
        { id: "tEmail", icon: "mailNew", label: "New Email", big: true, action: () => app.newMail() },
      ],
    },
    {
      name: "Manage Task",
      items: [
        {
          id: "complete",
          icon: "complete",
          label: "Mark Complete",
          title: "Mark Complete (Insert)",
          big: true,
          disabled: taskRo || !!tasks.current?.completed,
          action: () => tasks.markComplete(),
        },
        { id: "removeTask", icon: "delete", label: "Remove from List", title: "Remove from List (Delete)", big: true, disabled: taskRo, action: () => tasks.remove() },
      ],
    },
    {
      name: "Follow Up",
      items: [{ id: "followUp", icon: "flag", label: "Follow Up", big: true, menu: true, disabled: taskRo, action: followUpMenu }],
    },
    {
      name: "Current View",
      items: [
        {
          id: "showDone",
          icon: "complete",
          label: "Show Completed",
          big: true,
          pressed: tasks.showCompleted,
          action: () => tasks.setShowCompleted(!tasks.showCompleted),
        },
      ],
    },
    { name: "Find", items: [{ search: true }] },
  ]);

  const groups = $derived.by<Group[]>(() => {
    if (tab === "view") return app.section === "mail" ? viewMail : app.section === "calendar" ? viewCalendar : viewCommon;
    if (tab === "sendReceive") return sendReceive;
    if (tab === "folder") return folderTab;
    switch (app.section) {
      case "calendar":
        return homeCalendar;
      case "people":
        return homePeople;
      case "tasks":
        return homeTasks;
      default:
        return visibleHome;
    }
  });

  function onContext(e: MouseEvent) {
    if ((e.target as HTMLElement).closest("input")) return;
    e.preventDefault();
    app.openMenu(e.clientX, e.clientY, [
      { label: "Customise ribbon…", icon: "settings", action: () => (app.dialog = { kind: "customise" }) },
      { separator: true },
      { label: "Full ribbon", checked: !slim, action: () => app.setSetting("ribbon.mode", "full") },
      { label: "Slim ribbon", checked: slim, action: () => app.setSetting("ribbon.mode", "slim") },
    ]);
  }

  function findPeople(e: KeyboardEvent) {
    if (e.key === "Enter" && peopleQuery.trim()) {
      app.section = "people";
      people.group = null;
      people.setQuery(peopleQuery.trim());
    } else if (e.key === "Escape") {
      peopleQuery = "";
      (e.target as HTMLInputElement).blur();
    }
  }
</script>

{#snippet button(b: Btn, kind: "big" | "small")}
  <button
    class="rb {kind}"
    class:pressed={b.pressed}
    class:toggle={b.toggle}
    disabled={b.disabled}
    title={b.title ?? b.label}
    aria-pressed={b.pressed ?? undefined}
    onclick={(e) => b.action(e.currentTarget)}
  >
    <Icon name={b.icon} size={kind === "big" ? 32 : 16} />
    <span class="lbl">{b.label}{#if b.menu && kind === "big"}<span class="caret"><Icon name="chevronDown" size={10} /></span>{/if}</span>
    {#if b.menu && kind === "small"}<Icon name="chevronDown" size={12} />{/if}
  </button>
{/snippet}

{#snippet search()}
  <label class="find" class:slim>
    <Icon name="search" size={14} />
    <input
      placeholder="Search People"
      aria-label="Search People"
      bind:value={peopleQuery}
      onkeydown={findPeople}
    />
  </label>
{/snippet}

<div class="ribbon" class:slim>
  <div class="tabs" role="tablist">
    <button class="tab file" onclick={() => (app.backstage = true)}>File</button>
    {#each tabs as [id, label]}
      <button class="tab" class:on={tab === id} role="tab" aria-selected={tab === id} onclick={() => (tab = id)}>{label}</button>
    {/each}
  </div>

  <div class="body" role="toolbar" tabindex="-1" oncontextmenu={onContext}>
    <div class="groups">
      {#each groups as g, gi (g.name)}
        {#if slim && gi > 0}<span class="vsep"></span>{/if}
        <div class="group">
          <div class="items">
            {#each g.items as it}
              {#if "search" in it}
                {@render search()}
              {:else if "stack" in it}
                <div class="stack">
                  {#each it.stack as b (b.id)}
                    {@render button(b, "small")}
                  {/each}
                </div>
              {:else}
                {@render button(it, slim ? "small" : "big")}
              {/if}
            {/each}
          </div>
          {#if !slim}<div class="gname">{g.name}</div>{/if}
        </div>
      {/each}
    </div>
    <button
      class="mode"
      title={slim ? "Show the full ribbon" : "Switch to the slim ribbon"}
      onclick={() => app.setSetting("ribbon.mode", slim ? "full" : "slim")}
    >
      <Icon name={slim ? "chevronDown" : "chevronUp"} size={14} />
    </button>
  </div>
</div>

<style>
  .ribbon {
    flex: none;
    background: var(--bg-ribbon);
    border-bottom: 1px solid var(--border);
  }

  .tabs {
    display: flex;
    align-items: flex-end;
    height: 34px;
    padding: 0 8px;
    background: var(--strip);
    gap: 1px;
  }
  .tab {
    height: 28px;
    padding: 0 14px;
    border: 0;
    border-radius: var(--r) var(--r) 0 0;
    background: none;
    color: var(--strip-fg-dim);
    font-size: 13px;
    white-space: nowrap;
  }
  .tab:hover {
    background: var(--strip-hover);
    color: var(--strip-fg);
  }
  .tab.on {
    background: var(--bg-ribbon);
    color: var(--accent-text);
    font-weight: 600;
  }
  .tab.file {
    color: var(--strip-fg);
    font-weight: 600;
    margin-right: 4px;
  }

  .body {
    position: relative;
    display: flex;
    align-items: stretch;
    height: 94px;
    padding: 4px 34px 0 6px;
    outline: none;
  }
  .slim .body {
    height: 40px;
    padding-top: 0;
    align-items: center;
  }
  .groups {
    display: flex;
    align-items: stretch;
    min-width: 0;
    overflow: hidden;
  }
  .slim .groups {
    align-items: center;
    gap: 2px;
  }
  .group {
    display: flex;
    flex-direction: column;
    padding: 0 6px;
    position: relative;
  }
  .group + .group::before {
    content: "";
    position: absolute;
    left: 0;
    top: 6px;
    bottom: 8px;
    width: 1px;
    background: var(--divider);
  }
  .slim .group {
    padding: 0;
  }
  .slim .group::before {
    display: none;
  }
  .items {
    flex: 1;
    display: flex;
    align-items: flex-start;
    gap: 1px;
  }
  .slim .items {
    align-items: center;
  }
  .gname {
    height: 18px;
    text-align: center;
    font-size: 11px;
    color: var(--fg-4);
    white-space: nowrap;
  }
  .vsep {
    width: 1px;
    height: 20px;
    background: var(--border);
    margin: 0 5px;
  }

  .rb {
    border: 1px solid transparent;
    border-radius: var(--r);
    background: none;
    color: var(--fg);
    display: flex;
    align-items: center;
  }
  .rb:hover:not(:disabled) {
    background: var(--hover);
  }
  .rb:active:not(:disabled) {
    background: var(--press);
  }
  .rb:disabled {
    color: var(--fg-disabled);
  }
  .rb:disabled :global(.icon) {
    opacity: 0.45;
  }
  .rb.pressed {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 35%, transparent);
  }
  .rb.pressed:hover:not(:disabled) {
    background: color-mix(in srgb, var(--accent-soft) 70%, var(--sel));
  }

  .rb.big {
    flex-direction: column;
    justify-content: flex-start;
    gap: 3px;
    min-width: 50px;
    max-width: 92px;
    height: 70px;
    padding: 5px 5px 0;
  }
  .rb.big .lbl {
    font-size: 12px;
    line-height: 14px;
    text-align: center;
    overflow-wrap: break-word;
    text-wrap: balance;
  }
  .caret {
    display: inline-flex;
    vertical-align: middle;
    margin-left: 2px;
  }
  .caret :global(.icon) {
    display: inline;
  }

  .rb.small {
    height: 22px;
    gap: 6px;
    padding: 0 7px 0 5px;
    white-space: nowrap;
    font-size: 12.5px;
  }
  .slim .rb.small {
    height: 30px;
    padding: 0 8px 0 6px;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 1px;
    padding-top: 2px;
  }
  .slim .stack {
    flex-direction: row;
    padding-top: 0;
  }

  .find {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 6px 4px 0;
    width: 168px;
    height: 26px;
    padding: 0 8px;
    border: 1px solid var(--input-border);
    border-radius: var(--r);
    background: var(--bg-input);
    color: var(--fg-3);
  }
  .find.slim {
    margin-top: 0;
    width: 150px;
  }
  .find:focus-within {
    border-color: var(--accent);
  }
  .find input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: none;
    background: none;
    font-size: 12.5px;
    color: var(--fg);
  }
  .find input::placeholder {
    color: var(--fg-4);
  }

  .mode {
    position: absolute;
    right: 6px;
    bottom: 5px;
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
  .slim .mode {
    bottom: 8px;
  }
  .mode:hover {
    background: var(--hover);
    color: var(--fg);
  }
</style>
