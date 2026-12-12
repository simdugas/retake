# Session IDs and dependent takes

A session fixture runs again on every recording run. If it creates something on the
provider, such as an uploaded file or a stored response, the provider gives it a new ID
each time. A test that sends that ID breaks unless you re-record it in the same run.

Retake calls these tests *dependents*. A test take is a dependent of `_session.take` when
one of its requests contains an ID from the current `_session.take`. If you re-record
`_session.take` without its dependents, their takes refer to IDs that the new
`_session.take` doesn't have.

## What counts as an ID

Retake looks for IDs in the responses in `_session.take`, including stream events. It
counts only a whole JSON string value, never an object key or part of a string. The value
must have one of these shapes:

- A provider ID: 2 to 20 lowercase letters, then `_` or `-`, then at least 16 letters and
  digits with at least one of each. For example, `msg_01XFDUDYJgAACzvnptvVoYEL`,
  `file_011CNha8iCJcU1wXNR6q4V8w` and `chatcmpl-AbC123...`.
- A UUID, such as `550e8400-e29b-41d4-a716-446655440000`.

The IDs of [resources](resources.md) that `_session.take` recorded also count, whatever
their shape, if they have at least 8 characters.

Model names, stop reasons and ordinary words never match. A test take is a dependent when
any of its requests contains one of these IDs anywhere in its path, query or body. An ID
quoted in a prompt counts too.

## Recording a run with dependents

When `_session.take` has dependents, `retake record` works differently:

1. At the start, it lists the dependents and asks you to confirm. Without a terminal, such
   as in CI, it refuses unless you pass `--yes` or set `RETAKE_ASSUME_YES=1`.
2. It writes every take to `<name>.take.partial` as usual, but renames them all at the end
   of the run, not as each test passes.
3. At the end, it renames them only if the run re-recorded `_session.take` and every
   dependent, and they all passed.

When the run re-recorded all of them, the summary ends like this:

```text
finalized 4 take(s) at the end of the run (2 dependent(s) of _session.take re-recorded)
```

If the run made no requests outside tests, Retake keeps `_session.take` as it is. Its IDs
stay valid, so the run doesn't need to include the dependents. The summary then says
`finalized 1 take(s) at the end of the run (_session.take kept: ...)`.

Otherwise, Retake renames nothing and keeps every previous take unchanged. The run fails
and lists the tests you must include:

```text
retake: end-of-run finalization refused: 2 take(s) use IDs from the previous _session.take; no take was finalized and the previous takes are unchanged
retake: re-record them in one run; these tests must be included (1 missing):
retake:   tests/test_suite.py::test_b (tests/test_suite.py/test_b.take): not run
retake: the new recordings stay as .partial files; `retake clean` removes them
```

## If Retake stops during the run

If Retake itself stops during such a run, for example because it was killed or the
machine went down, it renames nothing. Run `retake finalize --takes-dir <dir>` to do the
end-of-run step on the files the run left. It does two things:

1. It completes `_session.take.partial`. It drops a last line that was cut off, and adds a
   footer with `"run_exit": null`, because the run never exited. Replay later warns that
   the recording run did not finish, as it does when a recording run exits with an error.
2. It renames every finished `.partial` file that the run wrote, if every dependent is
   among them.

If the stopped run made no requests outside tests, `retake finalize` removes its empty
`_session.take.partial` instead. It keeps the previous `_session.take`, and the dependents
don't need to be among the finished files.

`retake finalize` lists these `.partial` files and leaves them in place:

- files from tests that never ended
- recordings that Retake refused
- files from earlier runs

Retake marks a refused recording in its `.partial` file's header, so `retake finalize`
never completes a refused `_session.take.partial`. It then finalizes nothing, leaves the
previous takes as they are and exits 1.

A test that passed without making any request in the stopped run keeps its previous take.
Retake removes such a take only at the end of a run, and the stopped run never got there.

## Leftover `.partial` files

A crash, a refused recording or a refused end-of-run step leaves `.partial` files next to
the takes. Retake never replays them.

`retake clean --takes-dir <dir>` lists and removes every `*.take.partial` file in the
takes directory. With `--dry-run`, it only lists them.

`retake clean` also removes blob files in `_blobs/` that no take refers to, and
`--dry-run` lists them. See [Blobs](binary-content.md#blobs). If Retake can't read a take,
it removes no blobs, since that take could refer to any of them.

`retake clean` only deletes local files. Before it removes a `.partial` file, it copies
the resources that file recorded on the provider to `_resource.take`, so `retake reap` can
still delete them.

`retake init` sets up git for these files. In the current directory, it adds
`*.take.partial` and `_resource.take` to `.gitignore`. It also marks the blob files as
binary in `.gitattributes`, with a line such as `tests/takes/_blobs/** binary` that
follows `--takes-dir`. It creates either file if needed, and running it again changes
nothing.

### Symbolic links

Retake doesn't follow symbolic links inside the takes directory:

- If a `.partial` file is a link, `retake clean` removes the link, never the file it leads
  to.
- If a take or a directory is a link, `retake clean` can't tell which blobs are used
  behind it. It names the link, removes the other leftovers but no blobs, and exits 2. It
  does the same with `--dry-run`. Replace the link with the real file or directory, then
  run it again.
- `retake finalize` warns about a linked `.partial` file and doesn't finalize it.
- If `_session.take.partial` is a link, wherever it leads, `retake finalize` finalizes
  nothing and exits 2.
- If `_session.take` is a link, `retake record` and `retake finalize` exit 2, since they
  can't tell which takes depend on it.
