import argparse
import json
import os

import psutil


def main():
    parser = argparse.ArgumentParser(
        description="Print the memory and CPU time of a process tree as JSON."
    )
    parser.add_argument("--pid", type=int, action="append", default=[])
    parser.add_argument("--name")
    parser.add_argument("--command-contains")
    arguments = parser.parse_args()

    roots = [psutil.Process(pid) for pid in arguments.pid if psutil.pid_exists(pid)]
    if arguments.name and arguments.command_contains:
        roots.extend(find_by_command(arguments.name, arguments.command_contains))

    tree = {}
    for root in roots:
        tree[root.pid] = root
        for child in find_children(root):
            tree[child.pid] = child

    rows = [row for row in (read_process(process) for process in tree.values()) if row]
    print(json.dumps(rows))


def find_by_command(name, text):
    wanted_name = name.lower()
    wanted_text = text.lower()
    found = []
    for process in psutil.process_iter(["pid", "name"]):
        if process.pid == os.getpid() or (process.info["name"] or "").lower() != wanted_name:
            continue
        try:
            command = " ".join(process.cmdline()).lower()
        except psutil.Error:
            continue
        if wanted_text in command:
            found.append(process)
    return found


def find_children(process):
    try:
        return process.children(recursive=True)
    except psutil.Error:
        return []


def read_process(process):
    try:
        with process.oneshot():
            times = process.cpu_times()
            memory = process.memory_full_info()
            return {
                "pid": process.pid,
                "parent": process.ppid(),
                "name": process.name(),
                "command": process.cmdline(),
                "created_unix_s": process.create_time(),
                "private_working_set": memory.uss,
                "working_set": memory.rss,
                "private_commit": memory.private,
                "cpu_ms": (times.user + times.system) * 1000.0,
            }
    except psutil.Error:
        return None


if __name__ == "__main__":
    main()
