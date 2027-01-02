# Task braids

A read-only view of your workctl projects. It draws each project's tasks as a tree, with one coloured strand for every claim, and shows which tasks wait for your answer. It opens in a browser, and as a plugin in [Orca](https://github.com/stablyai/orca), where it also lists the agents that wait for you.

It is separate from `workctl dashboard`. It is not part of the workctl program or its releases: you run it from a clone of this repository.

**It runs only on Windows.** Starting and stopping the service and protecting its folder use programs that come with Windows. Nobody has tried it on macOS or Linux. It was tested on Windows 11 with Node 24.11, 24.19 and 25.0, workctl 0.2.0 and Orca 1.4.328. CI runs its tests on Windows Server 2025 with Node 24.

## Start it

You need [Node](https://nodejs.org) 24 or newer, and nothing else. In PowerShell, in the folder of this repository:

```powershell
mkdir -Force $HOME\.workctl-braids
copy braids\sources.example.json $HOME\.workctl-braids\sources.json
notepad $HOME\.workctl-braids\sources.json     # put your own projects in it
braids\braids.cmd start
braids\braids.cmd open                         # prints a link that connects your browser, once
```

Open the link. After that, http://127.0.0.1:63951/ is enough in that browser, also after a restart. `braids.cmd status` says what is running, and `braids.cmd stop` stops it. You can close the window in which you started it.

The project list:

```json
{
  "projects": [
    { "name": "Web shop", "root": "C:/code/web-shop" },
    { "name": "Garden diary", "root": "C:/code/garden-diary" }
  ],
  "hide": []
}
```

- `root` is the main checkout of a project, the folder with `.git\workctl.db` in it. Worktrees such as `../wt-cart-1` belong to it and need no line of their own. Ten projects at most.
- `hide` is only for the plugin. A workspace, branch or chat with one of these names in its own name is never shown or counted. Capitals, accents, spaces and look-alike letters make no difference.
- The service reads the list when it starts. Stop and start it after a change.

To use another port or another private folder, change `braids\plugin\service.json` before you start the service and before you install the plugin. Both read that file.

## In Orca

Start the service first. Then:

```powershell
orca plugin install "$PWD\braids\plugin"
```

Orca lists what the plugin asks for and waits for your approval. It needs three permissions:

| Permission | Why |
| --- | --- |
| `workspace:read` | To find the workspaces that belong to the projects in your list |
| `agent:read` | To ask which agents in those workspaces wait for a person |
| `workspace:write` | Only for the button that opens such a workspace or terminal |

Without an Orca that grants them, the tasks still show. Like every plugin with its own code, it runs as a normal program under your Windows account.

[The plugin's README](plugin/README.md) says what it asks Orca and what it does not.

## What you see

- **A strand** is a claim or a review that has not run out. It does not prove that an agent is running.
- **Needs your answer** marks a task in review whose summary begins with `Question: `. Answer with `workctl reopen <ID> --reason "<answer>"`. The view itself cannot change anything.
- **Agent waiting** (only in Orca) means that Orca reports an agent as waiting or blocked. Orca does not say what it asks. The agent is tied to a task only if its claim names its session: `workctl claim <ID> --agent <name>@<session ID>`.

## What it reads and keeps

- It reads the bytes of `.git\workctl.db` and its `-wal` file into memory. It never opens a ledger as a database, never writes to a project and puts no copy of a ledger on the disk.
- The service listens only on your own computer. Every request must be signed, and each signature works once. A browser gets its key through the link of `braids.cmd open`. To disconnect every browser, stop the service, delete `web.key` in the private folder and start it again.
- `$HOME\.workctl-braids` holds your project list, the keys and a log. Any program that runs under your account can read it.
- Every start reads the access lists of that folder and of everything in it, at any depth. It takes away every entry of an account other than yours and Windows itself (SYSTEM). If another account had an entry on the folder or on a key, the keys concerned are replaced, and browsers may need a new link. If an entry cannot be read or taken away, the service does not start. An administrator of the computer can still take access, and nothing is checked while the service runs.
- The private folder itself may not be a link, and there may be no links in it: no symbolic links, junctions or files with a second name (hard links). If there is one, or if a file of the service is a folder, `braids.cmd start` changes nothing and says which one it is and what to do. The folders above the private folder are not checked.
- Text that looks like a path, a password, a key or an address is hidden. That is a precaution and not a guarantee, so do not share screenshots without looking.
- A very large project loses its least useful text first, and the page says what is missing.

## Tests

```powershell
node braids\check.mjs
```

It runs every test and fails if one was skipped. The tests use temporary folders, a free port and made-up projects. On other systems it says that it did not run them.

`node --disable-warning=ExperimentalWarning braids\fixture.mjs 63942` only serves made-up data for the tests and for work on the page.
