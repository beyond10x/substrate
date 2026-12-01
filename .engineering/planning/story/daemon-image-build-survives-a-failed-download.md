---
format: aep.planning-md/3
id: story:daemon-image-build-survives-a-failed-download
kind: story
status: active
title: The daemon image build survives one failed download of bubblewrap
summary: The Chart lane failed three times on 2026-12-01 on HTTP 618 from the bubblewrap release download, fetched once with no retry (Dockerfile:50).
owner: substrate
revision: 7
transitions:
- {from: "draft", to: "proposed", at: "2026-12-01T07:31:53Z", actor: "human:operator", revision: 6}
- {from: "proposed", to: "active", at: "2026-12-01T07:31:53Z", actor: "human:operator", revision: 7, decided_on: {"recorded":{"approval":1}}}
---
# Story: the daemon image build survives one failed download of bubblewrap

## Found

The "Build the daemon image from this commit" step of the Chart lane failed three times on
2026-12-01 (main 331992d9 at 03:51 CET, PR #326 at 06:28 CET, main 90e46895 at 08:28 CET) on
`curl: (22) The requested URL returned error: 618` from
`curl -fL https://github.com/containers/bubblewrap/releases/download/v0.11.2/...`
(`Dockerfile:50`). The same URL answered 200 minutes later, and a rerun of each job got past the
download. The build fetches the archive once with no retry, so one transient answer turns the lane
red.

## Outcome

The download retries a transient failure five times, 5 s apart, and the archive is still checked
against its pinned digest before it is unpacked.

## Acceptance

1. The release-workflow test `the_bubblewrap_download_retries_a_transient_failure`
   (`xtask/tests/release_workflow.rs`) finds `--fail`, `--location`, `--retry 5`,
   `--retry-all-errors` and `--retry-delay 5` on the sandbox-builder stage's download line of the
   bubblewrap archive. Red on main: the line is `curl -fL ... -o ...`.
2. Regression guard, green on main: the test
   `the_bubblewrap_archive_is_checked_against_its_pin_before_it_is_unpacked` finds
   `echo '69abc30005d2186baf7737feacd8da35633b93cf5af38838ecff17c5f8e924f6  /tmp/bubblewrap.tar.xz' | sha256sum -c -`
   after the download line and before `tar -xJf /tmp/bubblewrap.tar.xz`.
