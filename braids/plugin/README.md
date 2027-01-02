# Task braids

A read-only view of workctl tasks, as a sidebar panel and a wide editor tab.

- **The service must be running.** It is in the folder above this one, in a clone of workctl. Its README says how to start it. If it is stopped, the panel says so and shows the command.
- The page has no network. It can ask this plugin's worker for two things: `braids.snapshot`, by project number, and `braids.open`, for a waiting agent it was shown.
- The worker asks the service on this computer. `service.json` has the port and the private folder, where `~` is your home folder. It signs each request with the key in that folder and accepts only a signed answer. The key itself is never sent.
- It asks Orca for three permissions. `workspace:read` finds the workspaces of the listed projects, `agent:read` asks which agents wait there, and `workspace:write` is only for the button that opens such a workspace or terminal. It reads no mail, no chat and no terminal, and runs no commands. Like every plugin with a worker, it still runs as a normal program under your Windows account.
- Orca's bots, folders without a project, projects that are not in your list and the names under `hide` are left out. Chat titles, task titles and session IDs never leave the worker.
- At most every nine seconds it checks at most 100 workspaces. The page says how many were left out, and how old a reading is.
- **Wide view:** choosing **Task braids** in the + menu makes a small empty file, `untitled.workctl-braids`, in the workspace that is open. The page never writes to it. Close the tab or delete the file when done, because workctl and Git see it as a new file.
