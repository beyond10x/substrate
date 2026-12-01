---
format: aep.planning-md/3
id: story:daemon-image-build-survives-a-failed-download
kind: story
status: draft
title: The daemon image build survives one failed download of bubblewrap
summary: The Chart lane failed twice on 2026-12-01 on HTTP 618 from the bubblewrap release download, fetched once with no retry (Dockerfile:50).
owner: substrate
revision: 2
---
# Story: the daemon image build survives one failed download of bubblewrap

## Found

The Chart lane's "Build the daemon image from this commit" step failed twice on 2026-12-01 (main
331992d9 at 02:51 UTC, PR #326 at 05:28 UTC) on `curl: (22) The requested URL returned error: 618`
from `curl -fL https://github.com/containers/bubblewrap/releases/download/v0.11.2/...`
(`Dockerfile:50`). The same URL answered 200 minutes later; a rerun of each job passed. The build
fetches the archive once with no retry, so one transient answer turns the lane red.

## Outcome

The download retries a transient failure a bounded number of times, and the archive is still
checked against its pinned digest before it is unpacked.

## Acceptance

1. `Dockerfile` fetches the bubblewrap archive with `curl --retry 5 --retry-all-errors
   --retry-delay 2` (or an equivalent bounded retry), and a release-workflow test reads that
   line. Red today: no retry.
2. Regression guard, green today: the archive is still checked with `sha256sum -c` against its pinned
   digest (`Dockerfile:51`) before it is unpacked.
