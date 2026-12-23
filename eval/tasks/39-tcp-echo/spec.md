# Echo over loopback TCP

Read the first line of standard input; it is the request message (without its line break). In one program, start a TCP server on `127.0.0.1` with an OS-chosen port, then connect a client to it. Use only the loopback interface.

The client sends the request bytes, then closes its sending side. The server accepts the connection, reads the request until the client closes its sending side, and answers with `echo: ` followed by the request text in upper case, then closes the connection. The client reads the response until the server closes.

Print:

`request: TEXT`
`response: TEXT`

where the second line holds the response exactly as the client received it. Output nothing else.
