# Server-side resources and `retake reap`

Some requests create things on the provider that outlive the test, such as uploaded files
and message batches. Retake keeps track of them while you record, so you can delete them
later with `retake reap`.

## What Retake tracks

While recording, Retake recognises the requests that create and delete these resources.
After each one that succeeds, it adds a `resource` record to the take:

```text
{"type":"resource","exchange":0,"provider":"anthropic","kind":"file","id":"file_011CNha8iCJcU1wXNR6q4V8w","action":"created"}
{"type":"resource","exchange":1,"provider":"anthropic","kind":"file","id":"file_011CNha8iCJcU1wXNR6q4V8w","action":"deleted"}
```

| Provider | Kind | Created by | Deleted by |
|---|---|---|---|
| `anthropic` | `file` | `POST /v1/files` | `DELETE /v1/files/{id}` |
| `anthropic` | `message_batch` | `POST /v1/messages/batches` | `DELETE /v1/messages/batches/{id}` |
| `openai` | `file` | `POST /v1/files` | `DELETE /v1/files/{id}` |

OpenAI batches can be cancelled but never deleted, so Retake doesn't track them. Their
input and output files are files, and Retake tracks those.

Retake doesn't track these yet:

- Skills and their versions
- Managed Agents objects: agents, sessions, environments, vaults and credentials, memory
  stores and deployments
- files created inside code execution or a Managed Agents session, rather than uploaded
- OpenAI uploads (`/v1/uploads`), vector stores and containers

If a recording creates any of these, you have to delete them yourself.

## Resources left after a recording

The recording summary lists the resources that the run created and didn't delete:

```text
retake: 1 resource(s) created by this recording and not deleted; `retake reap` deletes them:
retake:   file file_011CNha8iCJcU1wXNR6q4V8w (tests/test_files.py/test_upload.take, exchange 0)
```

Retake never refuses a recording because of them. A test may keep a resource on purpose,
or delete it in a teardown that Retake doesn't see.

## `_resource.take`

Sometimes the take that recorded a resource goes away. Retake then saves the resources it
created and didn't delete to `_resource.take` in the takes directory. This happens when:

- a recording doesn't become a take, because the test failed, Retake refused the
  recording or the end-of-run step, or the final scan found a secret
- a new recording replaces or removes a take
- `retake clean` removes a `.partial` file

`_resource.take` grows across runs, and is the list of work for `retake reap`. It
describes your recording account, not how your tests behave, so `retake init` adds it to
`.gitignore`.

If the take that a recording would replace is a symbolic link, or Retake can't read it,
Retake can't save its resources. So `retake record` refuses to record over it. If Retake
can't read only some of its lines, it replaces the take and warns.

## Deleting resources with `retake reap`

`retake reap` lists every resource that the committed takes and `_resource.take` say was
created and never deleted. Then it deletes them:

```text
$ retake reap --dry-run
retake: 2 outstanding resource(s) in tests/takes:
retake:   file file_011CNha8iCJcU1wXNR6q4V8w (from tests/test_files.py/test_upload.take, exchange 0)
retake:   message_batch msgbatch_013Zva2CMHLNnXjNJJKqJ2EF (_resource.take, from tests/test_batch.py/test_submit.take, exchange 0)
retake: dry run; nothing deleted
```

It uses your own credentials, as the SDKs do:

- Anthropic: `ANTHROPIC_API_KEY`, or else `ANTHROPIC_AUTH_TOKEN` as a bearer token.
- OpenAI: `OPENAI_API_KEY`, with `OPENAI_ORG_ID` and `OPENAI_PROJECT_ID` when you set
  them.

It sends the requests where `retake record` sends them: to `--record-anthropic-url`, else
`ANTHROPIC_BASE_URL`, else `https://api.anthropic.com`; and to `--record-openai-url`, else
`OPENAI_BASE_URL`, else `https://api.openai.com/v1`.

If one provider's key isn't set, `reap` still deletes the other provider's resources. It
reports the ones it couldn't delete and exits with code 1. If no provider it needs has a
key, it deletes nothing.

- **It asks before deleting anything.** Without a terminal, it refuses
  unless you pass `--yes` or set `RETAKE_ASSUME_YES=1`. `--dry-run` only lists the
  resources.
- **It deletes only IDs from `resource` records.** It never deletes anything else in your
  account.
- **A `404` counts as reaped.** If the provider no longer has a resource, `reap` treats it
  as deleted.
- **Batches may need a second run.** The provider can't delete a message batch that is
  still processing, so `reap` cancels it and tries again. If the batch is still
  cancelling, it stays on the list, and `reap` exits with code 1 and tells you to run it
  again later. A failed deletion also exits with code 1.

### What `reap` changes

`reap` never changes committed takes. It records what it deleted only in
`_resource.take`:

- An entry that `reap` settles leaves the file.
- If a committed take still names a resource that `reap` deleted, `reap` adds a record
  with `"action":"reaped"` to `_resource.take`. The resource then isn't listed again,
  until that take is re-recorded.

`_resource.take` is local, so another checkout lists those resources again. Deleting them
from there gets a `404`, which counts as reaped.

### Symbolic links

`reap` doesn't follow symbolic links in the takes directory. It warns about each linked
take or directory, since it can't list the resources in it. If `_resource.take` is a
link, `reap` deletes nothing and exits with code 2.

## Replay

Replay never creates anything on the provider. `resource` records are for information
only, replay serves the recorded IDs as they were recorded, and a replay run leaves
nothing for `reap` to do.

A test take whose requests use an ID from a `resource` record in `_session.take` is a
dependent of `_session.take`. See
[Session IDs and dependent takes](session-dependents.md).
