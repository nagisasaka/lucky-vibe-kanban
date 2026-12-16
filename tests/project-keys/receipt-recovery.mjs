// Called only by the disposable project-keys server harness.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";

export function readJsonResult(reply) {
  assert.equal(reply.content.length, 1);
  assert.equal(reply.content[0].type, "text");
  assert.deepEqual(JSON.parse(reply.content[0].text), reply.structuredContent);
  return reply.structuredContent;
}

export async function checkReceiptRecovery(
  rpc,
  instance,
  project,
  issue,
  other,
) {
  const call = (name, args) => rpc("tools/call", { name, arguments: args });
  const keys = { project_id: project.key, issue_id: issue.simple_id };
  const ids = { project_id: project.id, issue_id: issue.id };
  const url = `/projects/${project.id}/issues/${issue.id}`;
  const lookup = (args) =>
    call("get_operation", { request_id: args.request_id });
  async function assertStoredReceipt(args, submitted) {
    const observed = await lookup(args);
    // The submitting tool's Post belongs only to that delivery.
    const fields = { ...readJsonResult(submitted) };
    delete fields.post_call_instructions;
    assert.equal(observed.isError, submitted.isError);
    assert.deepEqual(readJsonResult(observed), fields);
  }
  const db = new DatabaseSync(join(instance, "data/db.v2.sqlite"));
  const originals = join(instance, "data/attachments", issue.id);
  async function triplet(name, args, first, status) {
    assert.equal(first.structuredContent.status, status, JSON.stringify(first));
    assert.equal(first.structuredContent.url, url);
    assert.equal(first.isError, status === "failed");
    assert.deepEqual(await call(name, { ...args, ...ids }), first);
    await assertStoredReceipt(args, first);
  }
  const category = (reply, expected) => {
    assert.equal(reply.isError, true);
    assert.equal(
      reply.structuredContent.error.category,
      expected,
      JSON.stringify(reply),
    );
  };
  try {
    for (const name of [
      "get_project",
      "list_issues",
      "list_tags",
      "search_issues",
      "create_issue",
      "create_tag",
    ]) {
      const reply = await call(name, {});
      category(reply, "validation");
      assert.match(
        reply.content[0].text,
        /project_required: supply project_id/,
      );
    }
    const children = await call("list_issues", {
      parent_issue_id: issue.simple_id,
    });
    assert.equal(children.isError, false);
    // An original already on disk must survive both kinds of rollback.
    const upload = {
      ...keys,
      request_id: randomUUID(),
      original_name: "existing.txt",
      data_base64: "YWJj",
    };
    await triplet(
      "upload_issue_attachment",
      upload,
      await call("upload_issue_attachment", upload),
      "succeeded",
    );
    const before = await readdir(originals);
    assert.equal(before.length, 1);
    for (const trigger of [
      "BEFORE UPDATE OF status ON remote_mcp_operations WHEN NEW.operation='upload_issue_attachment' AND NEW.status='succeeded'",
      "BEFORE INSERT ON attachments WHEN NEW.original_name='rejected.txt'",
    ]) {
      db.exec(
        `CREATE TRIGGER inject ${trigger} BEGIN SELECT RAISE(ABORT, 'fixture'); END`,
      );
      const args = {
        ...upload,
        original_name: "rejected.txt",
        request_id: randomUUID(),
      };
      const failed = await call("upload_issue_attachment", args);
      db.exec("DROP TRIGGER inject");
      await triplet("upload_issue_attachment", args, failed, "failed");
      assert.deepEqual(await readdir(originals), before);
      assert.equal(await readFile(join(originals, before[0]), "utf8"), "abc");
      const listed = await call("list_issue_attachments", keys);
      assert.deepEqual(
        listed.structuredContent.items.map((f) => f.original_name),
        ["existing.txt"],
      );
    }
    const newUpload = {
      ...upload,
      original_name: "rejected.txt",
      request_id: randomUUID(),
    };
    const savedUpload = await call("upload_issue_attachment", newUpload);
    await triplet(
      "upload_issue_attachment",
      newUpload,
      savedUpload,
      "succeeded",
    );
    assert.equal((await readdir(originals)).length, 2);

    const current = async () =>
      (await call("get_issue", keys)).structuredContent;
    const issueBefore = await current();
    const clone = {
      ...keys,
      request_id: randomUUID(),
      source_version_id: issueBefore.current_version_id,
      edit_token: issueBefore.edit_token,
    };
    const foreign = await call("get_issue", { ...keys, issue_id: other.id });
    category(
      await call("create_issue_version", {
        ...clone,
        edit_token: foreign.structuredContent.edit_token,
      }),
      "conflict",
    );
    category(await lookup(clone), "not_found");
    db.exec(
      "CREATE TRIGGER inject BEFORE UPDATE OF status ON remote_mcp_operations WHEN NEW.operation='create_issue_version' AND NEW.status IN ('succeeded','failed','uncertain') BEGIN SELECT RAISE(ABORT,'fixture'); END",
    );
    category(await call("create_issue_version", clone), "outcome_unknown");
    db.exec("DROP TRIGGER inject");
    category(
      await call("create_issue_version", {
        ...clone,
        source_version_id: randomUUID(),
      }),
      "conflict",
    );
    const uncertain = await lookup(clone);
    assert.equal(uncertain.structuredContent.status, "uncertain");
    assert.equal(uncertain.isError, true);
    const closed = await call("create_issue_version", clone);
    assert.equal(
      closed.structuredContent.operation_id,
      uncertain.structuredContent.operation_id,
    );
    assert.equal(closed.structuredContent.result.code, "clone_not_created");
    await triplet("create_issue_version", clone, closed, "failed");
    assert.equal(
      (await current()).current_version_id,
      issueBefore.current_version_id,
    );
    const newClone = { ...clone, request_id: randomUUID() };
    await triplet(
      "create_issue_version",
      newClone,
      await call("create_issue_version", newClone),
      "succeeded",
    );
    const issueSnapshot = await current();
    assert.equal(issueSnapshot.version_number, issueBefore.version_number + 1);
    // Only the original token belongs to this successful request.
    category(
      await call("create_issue_version", {
        ...newClone,
        edit_token: issueSnapshot.edit_token,
      }),
      "conflict",
    );

    const readVersion = async () =>
      (await call("get_issue_version", { ...keys, version_id: 1 }))
        .structuredContent;
    const versionSnapshot = await readVersion();
    for (const [name, fields] of [
      [
        "update_issue",
        {
          edit_token: issueSnapshot.edit_token,
          priority: null,
          clear_parent: false,
        },
      ],
      [
        "set_issue_acceptance_result",
        {
          edit_token: issueSnapshot.edit_token,
          version_id: versionSnapshot.version.id,
          acceptance_result: "must not be applied",
        },
      ],
    ]) {
      const args = { ...keys, ...fields, request_id: randomUUID() };
      category(await call(name, args), "validation");
      category(await lookup(args), "not_found");
    }
    assert.deepEqual(await current(), issueSnapshot);
    assert.deepEqual(await readVersion(), versionSnapshot);
    assert.ok(!Object.hasOwn(versionSnapshot, "edit_token"));

    const comment = {
      ...keys,
      request_id: randomUUID(),
      message: "one logical comment",
    };
    const replies = await Promise.all([
      call("create_issue_comment", comment),
      call("create_issue_comment", { ...comment, ...ids }),
    ]);
    const receipt = await lookup(comment);
    assert.equal(receipt.structuredContent.status, "succeeded");
    for (const reply of replies)
      assert.equal(
        reply.structuredContent.operation_id,
        receipt.structuredContent.operation_id,
      );
    for (const changed of [
      { message: "other payload" },
      { issue_id: other.id },
    ])
      category(
        await call("create_issue_comment", { ...comment, ...changed }),
        "conflict",
      );
    assert.equal(
      (await current()).comment_count,
      issueSnapshot.comment_count + 1,
    );
    const preview = await call("prepare_issue_delete", keys);
    const confirm = {
      project_id: project.key,
      request_id: randomUUID(),
      confirmation_token: preview.structuredContent.confirmation_token,
    };
    const removed = await call("confirm_issue_delete", confirm);
    assert.equal(removed.structuredContent.status, "succeeded");
    assert.ok(removed.structuredContent.post_call_instructions);
    await assertStoredReceipt(confirm, removed);
    await assertStoredReceipt(newUpload, savedUpload);
    console.log(
      "PASS: clone fencing/retry, original and receipt rollback, key/UUID and concurrent replay, empty patches, conditional Project diagnostics.",
    );
  } finally {
    db.close();
  }
}
