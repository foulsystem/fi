# Security policy

## Reporting a vulnerability

Report vulnerabilities privately through [GitHub private vulnerability reporting](https://github.com/foulsystem/fi/security/advisories/new). Do not open a public issue.

Include the commit, the system, and what triggers the problem. You will get a reply on the advisory, and credit in it unless you ask otherwise.

In scope:

- a credential that fi shows, logs, stores readable by others, or passes to a command it runs;
- a file of fi's data directory that another user of the machine can read;
- a login that another page or program can start, complete or intercept.

Not in scope: what a command run by the model does. fi runs commands with your rights and without asking, by design. Isolate it in a container or a virtual machine.
