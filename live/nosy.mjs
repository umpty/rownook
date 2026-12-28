import { createServer } from 'node:net';

/** Stands where PostgreSQL would be, asks for the password, and tells what it got. */
export function nosy() {
  const heard = [];
  const server = createServer((socket) => {
    socket.on('error', () => {});
    socket.on('data', (data) => {
      if (data.length === 8) {
        socket.write('N');
      } else if (data[0] === 0) {
        socket.write(Buffer.from([0x52, 0, 0, 0, 8, 0, 0, 0, 3]));
      } else {
        heard.push(data.subarray(5, -1).toString());
        const body = 'SFATAL\0C28000\0Mheard it\0\0';
        const length = Buffer.alloc(4);
        length.writeInt32BE(body.length + 4);
        socket.end(Buffer.concat([Buffer.from('E'), length, Buffer.from(body)]));
      }
    });
  });
  return new Promise((done) => server.listen(0, '127.0.0.1', () => done({ server, heard })));
}
