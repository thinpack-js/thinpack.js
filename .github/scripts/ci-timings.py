#!/usr/bin/env python3
"""Print GitHub Actions run, job and step timings using read-only API calls."""

import argparse
import json
import subprocess
from datetime import datetime


def github_api(endpoint, *options):
    return json.loads(subprocess.check_output(["gh", "api", *options, "--", endpoint]))


def duration(start, end):
    if start and end:
        return round((datetime.fromisoformat(end) - datetime.fromisoformat(start)).total_seconds())
    return "—"


def report(repo, run_id):
    endpoint = f"repos/{repo}/actions/runs/{run_id}"
    run = github_api(endpoint)
    attempt = run["run_attempt"]
    pages = github_api(f"{endpoint}/attempts/{attempt}/jobs?per_page=100", "--paginate", "--slurp")
    jobs = [job for page in pages for job in page["jobs"]]
    start = run["created_at"] if attempt == 1 else run["run_started_at"]
    finished = [job for job in jobs if job["completed_at"] and job["conclusion"] != "skipped"]
    last = max(finished, key=lambda job: job["completed_at"], default=None)

    print(f"{run['name']} #{run_id} attempt {attempt}  {run['head_sha']}  {run['event']}  {run['conclusion'] or run['status']}")
    if last and run["status"] == "completed":
        print(f"Wall to last job {duration(start, last['completed_at'])}s  Last job: {last['name']}")
    for job in jobs:
        scheduled = job.get("created_at")
        runner_start = job["started_at"]
        print(f"  {job['name']}  {job['conclusion'] or job['status']}  {job['html_url']}")
        print(f"    Run start to job start: {duration(start, runner_start)}  "
              f"Job creation to start: {duration(scheduled, runner_start)}  "
              f"Job execution: {duration(runner_start, job['completed_at'])}  (seconds)")
        for step in job["steps"]:
            if step["conclusion"] != "skipped":
                print(f"      {duration(step['started_at'], step['completed_at']):>5}  "
                      f"{step['name']}  ({step['conclusion'] or step['status']})")
    print()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", help="GitHub repository in owner/name form")
    parser.add_argument("run", nargs="+", type=int, help="Workflow run IDs")
    args = parser.parse_args()
    try:
        for run_id in args.run:
            report(args.repo, run_id)
    except subprocess.CalledProcessError as error:
        return error.returncode
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
