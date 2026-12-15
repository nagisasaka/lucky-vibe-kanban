"""Exercise the actual board SQL without a server build (stdlib SQLite fixture).
Run from the repository root: python3 tests/kanban/async-question-snapshot.py
Rust route tests separately cover serialization and the full page transaction.
"""
import json
from pathlib import Path
import re
import sqlite3
import unittest
import uuid

ROUTES = Path('crates/server/src/routes')
MODELS = Path('crates/db/src/models')
SOURCE = (ROUTES / 'board_run_events.rs').read_text()
QUERY = ((MODELS / 'question_commands.sql').read_text()
         + re.search(r'"(, question_runs AS .*?)",', SOURCE, re.S).group(1)
         + (ROUTES / 'sessions/active_question_attempts.sql').read_text()
         + (MODELS / 'pending_async_questions.sql').read_text()
         + re.search(r'let pending_rows:.*?r#"(.*?)"#', SOURCE, re.S).group(1))
SCHEMA = re.search(r'sqlx::raw_sql\(r#"(.*?)"#', SOURCE, re.S).group(1)


class SnapshotTests(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(':memory:')
        self.addCleanup(self.db.close)
        self.db.executescript(SCHEMA)
        self.attempts = {}
        for project, workspace, run in [('a', 'one', 'r1'), ('a', 'one', 'r2'),
                                         ('a', 'two', 'r3'), ('b', 'other', 'r4')]:
            self.db.execute('INSERT INTO agent_runs(id,workspace_id,session_id,status,provider_id) VALUES(?,?,?,?,?)',
                            (run, workspace, run, 'running', 'codex'))
            self.attempts[run] = uuid.uuid4()
            self.db.execute('INSERT INTO agent_run_attempts VALUES(?,?,?,?)',
                            (self.attempts[run].bytes, run, 1, 'running'))
        for project, workspace in [('a', 'one'), ('a', 'two'), ('b', 'other')]:
            # Two workspaces on the same issue must remain distinguishable.
            self.db.execute('INSERT INTO local_workspace_links VALUES(?,?,?)',
                            (workspace, project, project))
        for project in ['a', 'b']:
            self.db.execute('INSERT INTO local_issues VALUES(?,?,?)',
                            (project, project, project + '-1'))
        for run in ['r1', 'r2', 'r3', 'r4']:
            envelope = {'run_attempt_id': str(self.attempts[run]), 'payload': {
                'type': 'provider_extension', 'data': {
                    'provider_namespace': 'codex', 'provider_event': 'async_questions',
                    'payload': {'schema_version': 1, 'message_id': 'message', 'questions': [{'title': 'Choose'}, {'title': 'Another'}]}}}}
            self.db.execute('INSERT INTO agent_events(agent_run_id,run_attempt_id,sequence,event_envelope) VALUES(?,?,?,?)',
                            (run, self.attempts[run].bytes, 1, json.dumps(envelope)))

    def pending(self):
        return self.db.execute(QUERY, ('a', 'a', 'a')).fetchall()

    def test_partial_answers_across_sessions_and_workspace_identity(self):
        self.assertEqual([row[4] for row in self.pending()], ['one'] * 4 + ['two'] * 2)
        self.assertTrue(all(row[5] == 1 for row in self.pending()))
        for run in ['r1', 'r2']:
            for index in [0, 1]:
                self.db.execute("INSERT INTO agent_question_answers VALUES(?,?,?,'{}')",
                                (f'{self.attempts[run]}:message:{index}', run, uuid.uuid4().bytes))
                remaining = [row for row in self.pending() if row[4] == 'one']
                self.assertEqual(len(remaining), 3 - (['r1', 'r2'].index(run) * 2 + index))
        self.assertEqual({row[4] for row in self.pending()}, {'two'})

    def test_titles_cannot_answer_questions_and_invalid_questions_do_not_signal_attention(self):
        self.db.execute("UPDATE agent_events SET created_at='2026-01-01'")
        legacy = json.dumps({'payload': {'type': 'message', 'data': {'message': {
            'role': 'user', 'content': 'Question: Choose\nAnswer: Yes'}}}})
        self.db.execute("INSERT INTO agent_events(session_id,agent_run_id,run_attempt_id,sequence,event_envelope,created_at) VALUES('r1','r1',?,2,?,'2026-01-02')", (self.attempts['r1'].bytes, legacy))
        self.assertEqual([row[5] for row in self.pending() if row[1] == 'r1'], [1, 1])
        self.db.execute("UPDATE agent_runs SET request_envelope=?,created_at='2026-01-02' WHERE id='r2'",
                        (json.dumps({'input': {'content': 'Question: Another\nAnswer: Yes'}}),))
        self.assertEqual([row[5] for row in self.pending() if row[1] == 'r2'], [1, 1])
        self.db.execute("UPDATE agent_events SET event_envelope=json_set(event_envelope,'$.payload.data.payload.schema_version',2) WHERE agent_run_id='r3'")
        self.assertFalse(any(row[5] for row in self.pending() if row[1] == 'r3'))
        # Pending entries are retained for the unchanged speech consumer.
        self.assertEqual(len(self.pending()), 6)
        self.db.execute("UPDATE agent_events SET event_envelope=json_remove(event_envelope,'$.payload.data.payload.message_id') WHERE agent_run_id='r3'")
        self.assertFalse(any(row[1] == 'r3' for row in self.pending()))

    def test_identical_titles_original_and_retry_proof(self):
        self.db.execute("UPDATE agent_events SET event_envelope=json_set(event_envelope,'$.payload.data.payload.questions[1].title','Choose')")
        first, second = [f"{self.attempts['r1']}:message:{i}" for i in [0, 1]]
        def ids():
            return [row[3] for row in self.pending() if row[1] == 'r1']
        self.assertEqual(ids(), [first, second])
        request = uuid.uuid4()
        self.db.execute("INSERT INTO agent_question_answers VALUES(?,?,?,NULL)", (first, 'r1', request.bytes))
        def command(run, command_id, key, status='delivered'):
            payload = {'command_id': str(command_id), 'command': {'type': 'cancel'}}
            if key.startswith('question:'):
                payload['command'] = {'type': 'steer', 'data': {
                    'content': f'Answer\nLVK question: {first}\nLVK question answer: {command_id}'}}
            self.db.execute("INSERT INTO agent_run_commands(agent_run_id,command_id,command_envelope,idempotency_key,delivery_status) VALUES(?,?,?,?,?)",
                            (run, command_id.bytes, json.dumps(payload), key, status))
        # A reused request UUID alone cannot turn unrelated delivery into proof.
        command('r1', request, 'cancel')
        self.assertEqual(ids(), [first, second])
        self.db.execute("DELETE FROM agent_run_commands WHERE command_id=?", (request.bytes,))
        command('r1', request, f'question:{first}', 'failed')
        command('r1', uuid.uuid4(), f'question:{first}')
        retry = uuid.uuid4()
        command('r2', retry, f'question:{first}:{retry}')
        self.assertEqual(ids(), [first, second])
        retry = uuid.uuid4()
        command('r1', retry, f'question:{first}:{retry}')
        self.assertEqual(ids(), [second])

    def test_only_an_exact_later_user_marker_settles_each_question(self):
        attempt = self.attempts['r1']
        first, second = [f'{attempt}:message:{i}' for i in range(2)]
        # Vary ID lengths so the suffix window also contains the quoted marker.
        message = 'later-' + 'x' * 80
        later = f'{attempt}:{message}:0'

        def insert(sequence, payload):
            self.db.execute('INSERT INTO agent_events(agent_run_id,run_attempt_id,sequence,event_envelope) VALUES(?,?,?,?)',
                            ('r1', attempt.bytes, sequence, json.dumps({'payload': payload})))

        def reply(sequence, question, *, role='user', suffix='', match=True):
            key = uuid.uuid4()
            content = (f'青🔵\nLVK question: {second}\nLVK question: {question}'
                       f'\nLVK question answer: {key if match else uuid.uuid4()}{suffix}')
            insert(sequence, {'type': 'message', 'data': {'message': {
                'role': role, 'content': content, 'message_id': str(key)}}})

        def ids():
            return {row[3] for row in self.pending() if row[1] == 'r1'}

        # This valid-looking marker follows the first batch but precedes its own question.
        reply(2, later)
        insert(3, {'type': 'provider_extension', 'data': {
            'provider_namespace': 'codex', 'provider_event': 'async_questions',
            'payload': {'schema_version': 1, 'message_id': message, 'questions': [{'title': 'Next'}]}}})
        reply(4, second, role='assistant')
        reply(5, second, suffix=' ')
        reply(6, second, match=False)
        self.assertEqual(ids(), {first, second, later})
        reply(7, first)
        reply(8, first)
        self.assertEqual(ids(), {second, later})
        reply(9, later)
        self.assertEqual(ids(), {second})

    def test_no_longer_answerable_questions(self):
        for status in ['succeeded', 'failed', 'cancelled', 'crashed', 'audit_failed', 'cancelling']:
            with self.subTest(status=status):
                self.db.execute('UPDATE agent_runs SET status=? WHERE id=?', (status, 'r1'))
                self.assertFalse(any(row[1] == 'r1' for row in self.pending()))
        self.db.execute("UPDATE agent_runs SET status='running'")
        self.db.execute("UPDATE agent_run_attempts SET status='succeeded' WHERE agent_run_id='r1'")
        self.assertFalse(any(row[1] == 'r1' for row in self.pending()))
        self.db.execute("UPDATE agent_run_attempts SET status='running'")
        self.db.execute("INSERT INTO agent_run_attempts VALUES('retry','r1',2,'running')")
        self.assertFalse(any(row[1] == 'r1' for row in self.pending()))
        self.assertEqual(len(self.pending()), 4)


if __name__ == '__main__':
    unittest.main()
