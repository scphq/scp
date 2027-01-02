# @scp-dev/mesh

## 0.2.13

### Patch Changes

- Updated dependencies [99cb5f4]
  - @scp-dev/core@0.27.1
  - @scp-dev/broker@0.19.8
  - @scp-dev/hub@0.20.8

## 0.2.12

### Patch Changes

- Updated dependencies [13c4ce8]
  - @scp-dev/core@0.27.0
  - @scp-dev/broker@0.19.7
  - @scp-dev/hub@0.20.7

## 0.2.11

### Patch Changes

- Updated dependencies [c1d97bd]
- Updated dependencies [aac4513]
  - @scp-dev/core@0.26.6
  - @scp-dev/hub@0.20.6
  - @scp-dev/broker@0.19.6

## 0.2.10

### Patch Changes

- Updated dependencies [3d84683]
  - @scp-dev/core@0.26.5
  - @scp-dev/broker@0.19.5
  - @scp-dev/hub@0.20.5

## 0.2.9

### Patch Changes

- Updated dependencies [c781a6e]
  - @scp-dev/core@0.26.4
  - @scp-dev/hub@0.20.4
  - @scp-dev/broker@0.19.4

## 0.2.8

### Patch Changes

- Updated dependencies [4903412]
- Updated dependencies [fed3b2e]
  - @scp-dev/core@0.26.3
  - @scp-dev/broker@0.19.3
  - @scp-dev/hub@0.20.3

## 0.2.7

### Patch Changes

- Updated dependencies [4cb5759]
- Updated dependencies [cbceb3d]
- Updated dependencies [f01ba8a]
  - @scp-dev/core@0.26.2
  - @scp-dev/broker@0.19.2
  - @scp-dev/hub@0.20.2

## 0.2.6

### Patch Changes

- Updated dependencies [1db5425]
- Updated dependencies [853c9b1]
- Updated dependencies [0e5c0b4]
- Updated dependencies [2deab2b]
- Updated dependencies [8db76a9]
- Updated dependencies [f484b46]
- Updated dependencies [c310822]
- Updated dependencies [845bf58]
- Updated dependencies [426810e]
- Updated dependencies [62aa932]
- Updated dependencies [52f8ffe]
- Updated dependencies [72fa1a5]
- Updated dependencies [6e632de]
  - @scp-dev/core@0.26.1
  - @scp-dev/broker@0.19.1
  - @scp-dev/hub@0.20.1

## 0.2.5

### Patch Changes

- Updated dependencies [1379c2d]
- Updated dependencies [c3f48b3]
- Updated dependencies [572a67f]
- Updated dependencies [2c10dea]
- Updated dependencies [29431f3]
- Updated dependencies [535bc05]
- Updated dependencies [e187f9c]
- Updated dependencies [375ce6b]
- Updated dependencies [937a06e]
- Updated dependencies [f3cdbc3]
- Updated dependencies [86d94ad]
- Updated dependencies [3c09b3c]
- Updated dependencies [6f3d9ab]
- Updated dependencies [5ec6160]
- Updated dependencies [8d91238]
- Updated dependencies [c901397]
- Updated dependencies [19255ac]
- Updated dependencies [a49368d]
  - @scp-dev/broker@0.19.0
  - @scp-dev/hub@0.20.0
  - @scp-dev/core@0.26.0

## 0.2.4

### Patch Changes

- Updated dependencies [755ed47]
- Updated dependencies [6e223bd]
- Updated dependencies [f1b6e8a]
- Updated dependencies [322584d]
- Updated dependencies [54ad608]
- Updated dependencies [b43bc68]
- Updated dependencies [6c9d032]
- Updated dependencies [ff1ea2b]
- Updated dependencies [a2eb55a]
- Updated dependencies [ed2ddbd]
  - @scp-dev/broker@0.18.0
  - @scp-dev/hub@0.19.0
  - @scp-dev/core@0.25.0

## 0.2.3

### Patch Changes

- Updated dependencies [ef5189b]
- Updated dependencies [bd77723]
- Updated dependencies [7a52a74]
  - @scp-dev/broker@0.17.1
  - @scp-dev/core@0.24.0
  - @scp-dev/hub@0.18.1

## 0.2.2

### Patch Changes

- Updated dependencies [6ffd9c7]
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [93a7844]
- Updated dependencies [6911baf]
- Updated dependencies [c6aca44]
- Updated dependencies [93a7844]
- Updated dependencies [afcdb9d]
- Updated dependencies [93a7844]
  - @scp-dev/broker@0.17.0
  - @scp-dev/core@0.23.0
  - @scp-dev/hub@0.18.0

## 0.2.1

### Patch Changes

- Updated dependencies [542af06]
- Updated dependencies [542af06]
- Updated dependencies [542af06]
  - @scp-dev/core@0.22.0
  - @scp-dev/hub@0.17.0
  - @scp-dev/broker@0.16.0

## 0.2.0

### Minor Changes

- 5e71b0e: Addresses of this machine render as `local/<handle>` and the human as `local/`, and every other machine of the account renders as `<org>/<machine>/<handle>` once the hub names the account (SPEC 1.1). `me/` stays accepted as a deprecated input alias everywhere an address is read, so existing scripts, prompts, rules files and stored state keep working, and old and new brokers interoperate. A client whose `hello` does not list the new `local_addresses` capability, such as the hooks and MCP servers of sessions opened before an upgrade, keeps reading local addresses as `me/` on its connection. A runner's spawn request keeps `parent` as `me/<machine>/<handle>`, which older CLIs on the other machine link under. `cloud_status` reports the hub's `account`. Hubs refuse to create an account or organization named `local` or `me`, and a `#` segment, reserved for topics, never names an endpoint.

### Patch Changes

- Updated dependencies [5e71b0e]
- Updated dependencies [f762396]
  - @scp-dev/core@0.21.0
  - @scp-dev/hub@0.16.0
  - @scp-dev/broker@0.15.0

## 0.1.39

### Patch Changes

- Updated dependencies [7781b17]
- Updated dependencies [be36dff]
- Updated dependencies [a8b31f7]
- Updated dependencies [075d7ec]
- Updated dependencies [08e4102]
  - @scp-dev/broker@0.14.1
  - @scp-dev/hub@0.15.0
  - @scp-dev/core@0.20.0

## 0.1.38

### Patch Changes

- 0f93ebf: Bridges in both brokers wait out a hub update instead of hammering it. On the hub's `rollout` notice or close 4012, or on a drop while `GET /v1/rollout` reports an update, a bridge enters the state `updating` and logs that once. `cloud status` then shows "hub updating (rollout …), reconnecting when it's done". The bridge reads the rollout status at the hub's pace and links again after a random delay within the hub's spread. Sends made while it waits go to an outbox in the broker's database, which keeps them across restarts and caps them at 1000 per sender. Each answers `queued: true` under its `client_id`, and the outbox sends them in order once the bridge links again. `cloud_status` gains `state` and `rollout`.
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [0f93ebf]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [63b373b]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [475da0a]
- Updated dependencies [09ca09e]
- Updated dependencies [8a19510]
- Updated dependencies [0f93ebf]
- Updated dependencies [0f93ebf]
- Updated dependencies [475da0a]
- Updated dependencies [b66e87a]
- Updated dependencies [475da0a]
- Updated dependencies [b66e87a]
- Updated dependencies [b66e87a]
  - @scp-dev/broker@0.14.0
  - @scp-dev/hub@0.14.0
  - @scp-dev/core@0.19.0

## 0.1.37

### Patch Changes

- Updated dependencies [6f9ca82]
  - @scp-dev/broker@0.13.18

## 0.1.36

### Patch Changes

- Updated dependencies [fa81334]
  - @scp-dev/core@0.18.16
  - @scp-dev/broker@0.13.17
  - @scp-dev/hub@0.13.16

## 0.1.35

### Patch Changes

- Updated dependencies [a22ea73]
  - @scp-dev/broker@0.13.16

## 0.1.34

### Patch Changes

- Updated dependencies [5f3e105]
  - @scp-dev/core@0.18.15
  - @scp-dev/broker@0.13.15
  - @scp-dev/hub@0.13.15

## 0.1.33

### Patch Changes

- Updated dependencies [928a464]
  - @scp-dev/broker@0.13.14
  - @scp-dev/core@0.18.14
  - @scp-dev/hub@0.13.14

## 0.1.32

### Patch Changes

- Updated dependencies [2a7085f]
  - @scp-dev/core@0.18.13
  - @scp-dev/broker@0.13.13
  - @scp-dev/hub@0.13.13

## 0.1.31

### Patch Changes

- Updated dependencies [09c2669]
  - @scp-dev/core@0.18.12
  - @scp-dev/broker@0.13.12
  - @scp-dev/hub@0.13.12

## 0.1.30

### Patch Changes

- Updated dependencies [d7de0bd]
  - @scp-dev/core@0.18.11
  - @scp-dev/broker@0.13.11
  - @scp-dev/hub@0.13.11

## 0.1.29

### Patch Changes

- Updated dependencies [b1c14b5]
  - @scp-dev/core@0.18.10
  - @scp-dev/hub@0.13.10
  - @scp-dev/broker@0.13.10

## 0.1.28

### Patch Changes

- Updated dependencies [0f59570]
  - @scp-dev/core@0.18.9
  - @scp-dev/broker@0.13.9
  - @scp-dev/hub@0.13.9

## 0.1.27

### Patch Changes

- Updated dependencies [93f45ee]
  - @scp-dev/core@0.18.8
  - @scp-dev/broker@0.13.8
  - @scp-dev/hub@0.13.8

## 0.1.26

### Patch Changes

- Updated dependencies [f2da524]
  - @scp-dev/core@0.18.7
  - @scp-dev/broker@0.13.7
  - @scp-dev/hub@0.13.7

## 0.1.25

### Patch Changes

- Updated dependencies [2038a9c]
  - @scp-dev/broker@0.13.6
  - @scp-dev/core@0.18.6
  - @scp-dev/hub@0.13.6

## 0.1.24

### Patch Changes

- Updated dependencies [f092412]
  - @scp-dev/core@0.18.5
  - @scp-dev/broker@0.13.5
  - @scp-dev/hub@0.13.5

## 0.1.23

### Patch Changes

- Updated dependencies [4989901]
  - @scp-dev/core@0.18.4
  - @scp-dev/broker@0.13.4
  - @scp-dev/hub@0.13.4

## 0.1.22

### Patch Changes

- Updated dependencies [f05c1a3]
  - @scp-dev/broker@0.13.3
  - @scp-dev/core@0.18.3
  - @scp-dev/hub@0.13.3

## 0.1.21

### Patch Changes

- Updated dependencies [898fd9e]
  - @scp-dev/broker@0.13.2
  - @scp-dev/core@0.18.2
  - @scp-dev/hub@0.13.2

## 0.1.20

### Patch Changes

- Updated dependencies [5c998c2]
  - @scp-dev/core@0.18.1
  - @scp-dev/broker@0.13.1
  - @scp-dev/hub@0.13.1

## 0.1.19

### Patch Changes

- Updated dependencies [f65ee3e]
  - @scp-dev/core@0.18.0
  - @scp-dev/broker@0.13.0
  - @scp-dev/hub@0.13.0

## 0.1.18

### Patch Changes

- Updated dependencies [673d1be]
- Updated dependencies [4f8d617]
  - @scp-dev/broker@0.12.1
  - @scp-dev/core@0.17.1
  - @scp-dev/hub@0.12.2

## 0.1.17

### Patch Changes

- Updated dependencies [5bec4a0]
  - @scp-dev/core@0.17.0
  - @scp-dev/broker@0.12.0
  - @scp-dev/hub@0.12.1

## 0.1.16

### Patch Changes

- Updated dependencies [78c00d4]
  - @scp-dev/hub@0.12.0
  - @scp-dev/broker@0.11.3

## 0.1.15

### Patch Changes

- Updated dependencies [a2c4406]
- Updated dependencies [075a127]
  - @scp-dev/core@0.16.0
  - @scp-dev/broker@0.11.2
  - @scp-dev/hub@0.11.2

## 0.1.14

### Patch Changes

- Updated dependencies [6adf46a]
  - @scp-dev/core@0.15.0
  - @scp-dev/broker@0.11.1
  - @scp-dev/hub@0.11.1

## 0.1.13

### Patch Changes

- Updated dependencies [1538046]
- Updated dependencies [b43ec2c]
  - @scp-dev/core@0.14.0
  - @scp-dev/broker@0.11.0
  - @scp-dev/hub@0.11.0

## 0.1.12

### Patch Changes

- Updated dependencies [968c1d2]
  - @scp-dev/core@0.13.1
  - @scp-dev/broker@0.10.1
  - @scp-dev/hub@0.10.3

## 0.1.11

### Patch Changes

- Updated dependencies [770d3ec]
  - @scp-dev/core@0.13.0
  - @scp-dev/broker@0.10.0
  - @scp-dev/hub@0.10.2

## 0.1.10

### Patch Changes

- Updated dependencies [936f194]
- Updated dependencies [88edeea]
  - @scp-dev/broker@0.9.0
  - @scp-dev/core@0.12.0
  - @scp-dev/hub@0.10.1

## 0.1.9

### Patch Changes

- 7692493: Historic agents: an agent with no activity (a call, a hook, a read or a message to it) for `LIMITS.historicAfterS` (3600 s, `Infinity` disables it) is historic. `list`, `peers` and `snapshot` leave it out unless `all` or `historic` is set, views carry `active_at` and `historic: true`, and mail, wake and reach are unchanged. Endpoints gain a `mail_at` column. The hub derives the flag from mirrored `active_at` and the traffic it sees, filters its `list`, and serves `/v1/dashboard/overview` and `/v1/dashboard/graph` without historic agents unless `historic=1`. `relay_list` and `relay_peers` take `historic`, and `swarm list` and `swarm peers` show them with `--all` and count what they hide. SPEC section 11.4 describes it.
- Updated dependencies [7692493]
- Updated dependencies [7692493]
- Updated dependencies [6448ba2]
  - @scp-dev/core@0.11.0
  - @scp-dev/hub@0.10.0
  - @scp-dev/broker@0.8.0

## 0.1.8

### Patch Changes

- Updated dependencies [14ea99a]
- Updated dependencies [14ea99a]
  - @scp-dev/core@0.10.1
  - @scp-dev/hub@0.9.1
  - @scp-dev/broker@0.7.3

## 0.1.7

### Patch Changes

- Updated dependencies [6881d37]
- Updated dependencies [6881d37]
  - @scp-dev/hub@0.9.0
  - @scp-dev/core@0.10.0
  - @scp-dev/broker@0.7.2

## 0.1.6

### Patch Changes

- Updated dependencies [e536f39]
  - @scp-dev/broker@0.7.1

## 0.1.5

### Patch Changes

- Updated dependencies [6e8e028]
  - @scp-dev/core@0.9.0
  - @scp-dev/broker@0.7.0
  - @scp-dev/hub@0.8.3

## 0.1.4

### Patch Changes

- Updated dependencies [bba5dc8]
  - @scp-dev/hub@0.8.2
  - @scp-dev/broker@0.6.4

## 0.1.3

### Patch Changes

- Updated dependencies [906bb6c]
  - @scp-dev/hub@0.8.1
  - @scp-dev/broker@0.6.3

## 0.1.2

### Patch Changes

- Updated dependencies [bce21aa]
  - @scp-dev/hub@0.8.0
  - @scp-dev/core@0.8.0
  - @scp-dev/broker@0.6.2

## 0.1.1

### Patch Changes

- Updated dependencies [a4ebb80]
- Updated dependencies [b866b51]
  - @scp-dev/core@0.7.1
  - @scp-dev/broker@0.6.1
  - @scp-dev/hub@0.7.3

## 0.1.0

### Minor Changes

- a6ed4fe: Mesh links are sealed. `mesh_hello` carries a fresh X25519 key, `mesh_auth` signs both keys and which side dialed, and after the handshake every frame is a binary AES-256-GCM frame with a key per direction and a frame counter as its nonce, so a tap on the path reads nothing and a replayed, altered or cleartext frame closes the link. This changes the experimental wire: update every machine of a mesh together. A listener closes connections past 64 still authenticating, a machine whose name already has a live link under another machine key is refused along with its records, and a sender sends its newer record before a forward, so a worker that claimed its endpoint just before handing back its result is known on the other machine. Records carry the wake binding and, after a rename, the previous handle, so a renamed endpoint keeps its threads on other machines. `swarm mesh init --account-key -` reads the key from stdin, and `init`, `listen`, `on` and `off` say that `swarm daemon restart` applies them.

### Patch Changes

- Updated dependencies [adff5e5]
- Updated dependencies [adff5e5]
  - @scp-dev/core@0.7.0
  - @scp-dev/broker@0.6.0
  - @scp-dev/hub@0.7.2

## 0.0.11

### Patch Changes

- Updated dependencies [03447b6]
  - @scp-dev/core@0.6.0
  - @scp-dev/broker@0.5.1
  - @scp-dev/hub@0.7.1

## 0.0.10

### Patch Changes

- Updated dependencies [7600fb6]
  - @scp-dev/core@0.5.0
  - @scp-dev/broker@0.5.0
  - @scp-dev/hub@0.7.0

## 0.0.9

### Patch Changes

- Updated dependencies [4fbdc8f]
- Updated dependencies [53c05c3]
  - @scp-dev/core@0.4.0
  - @scp-dev/broker@0.4.2
  - @scp-dev/hub@0.6.3

## 0.0.8

### Patch Changes

- Updated dependencies [b8d27cf]
  - @scp-dev/core@0.3.1
  - @scp-dev/broker@0.4.1
  - @scp-dev/hub@0.6.2

## 0.0.7

### Patch Changes

- Updated dependencies [22e3409]
- Updated dependencies [e17aac8]
  - @scp-dev/core@0.3.0
  - @scp-dev/broker@0.4.0
  - @scp-dev/hub@0.6.1

## 0.0.6

### Patch Changes

- Updated dependencies [b571297]
- Updated dependencies [d1570ab]
  - @scp-dev/core@0.2.0
  - @scp-dev/broker@0.3.0
  - @scp-dev/hub@0.6.0

## 0.0.5

### Patch Changes

- Updated dependencies [100a961]
- Updated dependencies [100a961]
  - @scp-dev/core@0.1.6
  - @scp-dev/broker@0.2.1
  - @scp-dev/hub@0.5.1

## 0.0.4

### Patch Changes

- Updated dependencies [868ec53]
- Updated dependencies [0a511fc]
  - @scp-dev/hub@0.5.0
  - @scp-dev/broker@0.2.0
  - @scp-dev/core@0.1.5

## 0.0.3

### Patch Changes

- Updated dependencies [5be17ee]
  - @scp-dev/hub@0.4.0
  - @scp-dev/broker@0.1.6

## 0.0.2

### Patch Changes

- Updated dependencies [44d3bf6]
  - @scp-dev/core@0.1.4
  - @scp-dev/broker@0.1.5
  - @scp-dev/hub@0.3.1

## 0.0.1

### Patch Changes

- Updated dependencies [4422a53]
- Updated dependencies [171958d]
  - @scp-dev/core@0.1.3
  - @scp-dev/broker@0.1.4
  - @scp-dev/hub@0.3.0
