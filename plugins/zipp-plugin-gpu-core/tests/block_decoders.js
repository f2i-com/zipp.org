// Every value of three rows of Q4_K and Q6_K blocks as the WGSL decoder that
// gpu-lab's matmuls use reads it, against the JavaScript decoder:
// [{format, wrong, columns}], `columns` the first few wrong ones of a block.
async () => {
  const {createRuntime} = __zgpuModules['src/runtime.mjs'];
  const {decodeFour} = __zgpuModules['src/backends/webgpu-llm.mjs'];
  const {quantized} = __zgpuModules['tests/llm-cases.mjs'];
  const runtime = await createRuntime({backend: 'webgpu'}), device = runtime.impl.device, U = GPUBufferUsage, report = [];
  const K = 512, N = 3, size = K * N * 4;
  for (const format of ['q4_k', 'q6_k']) {
    const {blocks, floats} = quantized(format, K * N, 9), padded = new Uint8Array(Math.ceil(blocks.length / 4) * 4);
    padded.set(blocks);
    const code = `@group(0) @binding(0) var<storage, read> B: array<u32>;
@group(0) @binding(1) var<storage, read_write> O: array<f32>;
${decodeFour(format)}
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
  let e = id.x;
  if (e < ${K * N}u) { O[e] = four(e / ${K}u, ${K}u, (e % ${K}u) & ~3u)[e & 3u]; }
}`;
    const layout = device.createBindGroupLayout({entries: ['read-only-storage', 'storage'].map((type, binding) => ({binding, visibility: GPUShaderStage.COMPUTE, buffer: {type}}))});
    const pipeline = await device.createComputePipelineAsync({layout: device.createPipelineLayout({bindGroupLayouts: [layout]}),
      compute: {module: device.createShaderModule({code}), entryPoint: 'main'}});
    const input = device.createBuffer({size: padded.length, usage: U.STORAGE | U.COPY_DST}), output = device.createBuffer({size, usage: U.STORAGE | U.COPY_SRC});
    const staging = device.createBuffer({size, usage: U.COPY_DST | U.MAP_READ});
    device.queue.writeBuffer(input, 0, padded);
    const encoder = device.createCommandEncoder(), pass = encoder.beginComputePass();
    pass.setPipeline(pipeline);
    pass.setBindGroup(0, device.createBindGroup({layout, entries: [input, output].map((buffer, binding) => ({binding, resource: {buffer}}))}));
    pass.dispatchWorkgroups(K * N / 64); pass.end();
    encoder.copyBufferToBuffer(output, 0, staging, 0, size);
    device.queue.submit([encoder.finish()]);
    await staging.mapAsync(GPUMapMode.READ);
    const got = new Float32Array(staging.getMappedRange().slice(0)), wrong = [];
    staging.unmap();
    for (let i = 0; i < got.length; i++) if (!(Math.abs(got[i] - floats[i]) <= 1e-5 * (1 + Math.abs(floats[i])))) wrong.push(i % 256);
    for (const buffer of [input, output, staging]) buffer.destroy();
    report.push({format, wrong: wrong.length, columns: [...new Set(wrong)].slice(0, 8)});
  }
  runtime.dispose();
  return report;
}
