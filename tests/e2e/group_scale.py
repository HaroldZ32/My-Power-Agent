"""Count primary orders once across 128 same-name groups on a local daemon."""
from pathlib import Path
from tempfile import TemporaryDirectory
from time import perf_counter
import json
import statistics

from roadmap_lab import Lab, nonce
from work_groups import member


def exercise(lab):
    lab.env.update(MPA_HOST_MODE="off")
    with lab.serve():
        lab.new_project("a")
        for agent in ("7451", "7452", "7453"):
            lab.spawn(agent)
            lab.write("a", action="join", agent=agent, harness="pi")
        lab.write("a", action="leader", agent="7451")
        ids = [lab.write("a", action="create", outcome=f"Order {n}", scope="tests",
                         acceptance="Manual verification")["id"] for n in range(80)]
        board = lab.board()
        scope = dict(project="a", instance=board["instance"])

        def details(group_id):
            return lab.api("secretary", action="groups.detail", group_id=group_id, **scope)

        def groups():
            return lab.api("secretary", action="groups.list", **scope)

        base = groups()
        version = base["version"]
        people = [member(p) for p in base["roster"]]

        def write(**plan):
            nonlocal version
            cmd = dict(version=version, plan=plan, **scope)
            review = lab.api("secretary", action="groups.preview", **cmd)
            out = lab.api("secretary", action="groups.apply", request_id=nonce(),
                          review_id=review["review_id"], **cmd)
            assert out["version"] > version
            version = out["version"]
            return out["group_id"]

        created = [write(kind="create", name="Review", members=people,
                         contact="7452") for _ in range(128)]
        assert len(set(created)) == 128
        for i, order in enumerate(ids):
            write(kind="assign", group_id=created[i], order_id=order,
                  collaborators=[created[(i + 1) % len(ids)], created[-1]])
        for i in range(0, len(ids), 2):
            write(kind="assign", group_id=created[100], order_id=ids[i],
                  collaborators=[created[i], created[-1]])

        times = []
        for _ in range(16):
            start = perf_counter()
            final = groups()
            times.append((perf_counter() - start) * 1000)
        assert len(final["groups"]) == 128
        assert sum(g["members"] for g in final["groups"]) == 384
        assert sum(g["orders"] for g in final["groups"]) == 80 and final["ungrouped"]["orders"] == 0
        assert {o["order_id"] for o in details(created[-1])["collaborating"]} == set(ids)
        assert len(details(created[100])["orders"]) == 40
        assert details(created[0])["order_history"][0]["order_id"] == ids[0]
        assert board == lab.board()
        print("128 groups · 384 current memberships · 80 primary orders · 40 moves · 80 shared orders")
        print(f"Local list median {statistics.median(times):.1f} ms, max {max(times):.1f} ms, "
              f"{len(json.dumps(final).encode())} bytes")


if __name__ == "__main__":
    with TemporaryDirectory(prefix="mpa-group-scale-") as tmp:
        exercise(Lab(Path(tmp)))
