"""Provision an isolated Mongo replica set with a database-local fixture account."""
from contextlib import contextmanager
import json
from pathlib import Path
import re
import secrets
import subprocess
from time import monotonic, sleep


def output(*args, **kwargs):
    return subprocess.check_output(args, text=True, timeout=120, **kwargs).strip()


def wait_for_mongod(container):
    # docker run -d returns before mongod is listening, especially on a cold runner.
    command = ('docker', 'exec', container, 'mongosh', '--quiet',
               'mongodb://127.0.0.1/?directConnection=true&serverSelectionTimeoutMS=1000',
               '--eval', 'quit(db.adminCommand({ping:1}).ok === 1 ? 0 : 1)')
    deadline = monotonic() + 30
    while monotonic() < deadline:
        try:
            probe = subprocess.run(command, capture_output=True, timeout=5, check=False)
            if probe.returncode == 0:
                return
        except subprocess.TimeoutExpired:
            pass
        if output('docker', 'inspect', '--format', '{{.State.Running}}', container) != 'true':
            break
        sleep(0.25)
    subprocess.run(['docker', 'logs', '--tail', '30', container], timeout=5, check=False)
    raise RuntimeError('fixture mongod did not become ready to initialize')


@contextmanager
def fixture_replica_set(database):
    with fixture_replica_databases({"fixture": database}) as (uris, mongo, internal):
        yield uris["fixture"], mongo, internal["fixture"]


@contextmanager
def fixture_replica_databases(databases):
    """Provision distinct database-local credentials on one disposable replica set."""
    image = re.search(r'image: (mongo:\S+)', Path('compose.yaml').read_text())[1]
    passwords = {user: secrets.token_hex(32) for user in databases}
    users = [
        {"user": user, "pwd": passwords[user], "roles": [{"role": "readWrite", "db": database}]}
        for user, database in databases.items()
    ]
    container = output('docker', 'run', '-d', '-p', '127.0.0.1::27017', '--entrypoint', 'sh', image,
                       '-ec', 'umask 077; openssl rand -base64 48 > /tmp/key; '
                       'mkdir /tmp/fixture-db; chown mongodb /tmp/fixture-db /tmp/key; '
                       'exec gosu mongodb mongod --dbpath /tmp/fixture-db --replSet fixture '
                       '--keyFile /tmp/key --bind_ip_all')

    def mongo(js):
        return output('docker', 'exec', '-i', container, 'mongosh', '--quiet', '--nodb', '--file', '/dev/stdin', input=js)

    try:
        wait_for_mongod(container)
        port = output('docker', 'port', container, '27017/tcp').split(':')[-1]
        # Only localhost inside the new container may bootstrap its first user.
        mongo('''const c = new Mongo("mongodb://127.0.0.1/?directConnection=true&serverSelectionTimeoutMS=10000");
            const admin=c.getDB("admin"); if (!admin.runCommand({replSetInitiate:{_id:"fixture",members:[{_id:0,host:"localhost:27017"}]}}).ok) throw Error("init failed");
            const deadline=Date.now()+20000; while (!admin.runCommand({hello:1}).isWritablePrimary) { if(Date.now()>deadline) throw Error("no primary"); sleep(100); }
            const bootstrap="''' + secrets.token_hex(32) + '''";
            admin.createUser({user:"bootstrap",pwd:bootstrap,roles:["root"]});
            admin.auth("bootstrap",bootstrap);
            for (const user of ''' + json.dumps(users) + ''') admin.createUser(user);''')
        uris = {
            user: f'mongodb://{user}:{password}@127.0.0.1:{port}/?authSource=admin&directConnection=true&serverSelectionTimeoutMS=5000'
            for user, password in passwords.items()
        }
        internal = {user: uri.replace(":" + port + "/", ":27017/") for user, uri in uris.items()}
        yield uris, mongo, internal
    finally:
        subprocess.run(['docker', 'rm', '-fv', container], check=True, stdout=subprocess.DEVNULL)
