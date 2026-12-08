// BF16 values are represented by exactly representable floats between operations.
float cast_bf(float v, int bf) {
    if (!bf || !isfinite(v))
        return v;
    uint bits = as_uint(v);
    return as_float((bits + 0x7fffu + ((bits >> 16) & 1u)) & 0xffff0000u);
}
#pragma OPENCL FP_CONTRACT OFF
__kernel void rtc_velocity(__global float *out, __global const float *velocity,
                           __global const float *latent, __global const float *prefix,
                           float sigma, float gain, int bf) {
    int i = get_global_id(0), row = i / 64, ch = i % 64;
    float v = velocity[i], weight = prefix[row*21+20];
    if (row && ch < 20 && weight > 0) {
        float clean = latent[i] - sigma*v;
        v = cast_bf(v - (fmin(prefix[0],gain)*weight)*(prefix[row*21+ch]-clean), bf);
    }
    out[i] = v;
}
#pragma OPENCL FP_CONTRACT ON
int4 coords(int i, int4 s) {
    return (int4)(i / (s.y * s.z * s.w), i / (s.z * s.w) % s.y, i / s.w % s.z, i % s.w);
}
int index4(int4 q, int4 s) { return ((q.x * s.y + q.y) * s.z + q.z) * s.w + q.w; }
__kernel void element(__global float *o, __global const float *a, __global const float *b, int4 so,
                      int4 sa, int4 sb, int op, int axis, int arg, float scale, int bf) {
    int i = get_global_id(0);
    int4 q = coords(i, so);
    float v;
    if (op == 8) {
        int t = q[axis];
        q[axis] = q[arg];
        q[arg] = t;
        v = a[index4(q, sa)];
    } else if (op == 9) {
        q[axis] += arg;
        v = a[index4(q, sa)];
    } else if (op == 10) {
        if (q[axis] < sa[axis])
            v = a[index4(q, sa)];
        else {
            q[axis] -= sa[axis];
            v = b[index4(q, sb)];
        }
    } else {
        v = a[index4(min(q, sa - 1), sa)];
        switch (op) {
        case 1:
            v += b[index4(min(q, sb - 1), sb)];
            break;
        case 2:
            v *= b[index4(min(q, sb - 1), sb)];
            break;
        case 3:
            v /= b[index4(min(q, sb - 1), sb)];
            break;
        case 4:
            v *= scale;
            break;
        case 5:
            v = -v;
            break;
        case 6:
            v = fmax(v, 0.f);
            break;
        case 7:
            v = v / (1.f + exp(-v));
            break;
        }
    }
    o[i] = cast_bf(v, bf);
}
__kernel void gemm(__global float *o, __global const float *a, __global const float *b, int m,
                   int k, int n, int bf) {
    int tx = get_local_id(0), ty = get_local_id(1), z = get_group_id(2);
    int row = get_group_id(1) * 32, col = get_group_id(0) * 32, id = ty * 8 + tx;
    __local float A[32][17], B[16][33];
    float acc[4][4] = {{0}};
    for (int base = 0; base < k; base += 16) {
        for (int j = id; j < 512; j += 64) {
            int r = j / 16, c = j % 16;
            A[r][c] = row + r < m && base + c < k ? a[(z * m + row + r) * k + base + c] : 0;
            r = j / 32;
            c = j % 32;
            B[r][c] = base + r < k && col + c < n ? b[(z * k + base + r) * n + col + c] : 0;
        }
        barrier(CLK_LOCAL_MEM_FENCE);
#pragma unroll
        for (int t = 0; t < 16; t++) {
#pragma unroll
            for (int r = 0; r < 4; r++) {
#pragma unroll
                for (int c = 0; c < 4; c++)
                    acc[r][c] = fma(A[ty + 8 * r][t], B[t][tx + 8 * c], acc[r][c]);
            }
        }
        barrier(CLK_LOCAL_MEM_FENCE);
    }
    for (int r = 0; r < 4; r++)
        for (int c = 0; c < 4; c++)
            if (row + ty + 8 * r < m && col + tx + 8 * c < n)
                o[(z * m + row + ty + 8 * r) * n + col + tx + 8 * c] = cast_bf(acc[r][c], bf);
}
// One group per vector. The axis stride handles both RMSNorm layouts.
__kernel void normalize(__global float *o, __global const float *a, __global const float *w,
                        int width, int stride, int wan, int bf) {
    int row = get_group_id(0), lane = get_local_id(0),
        base = (row / stride) * width * stride + row % stride;
    __local float sums[64];
    float sum = 0;
    for (int j = lane; j < width; j += 64) {
        float v = a[base + j * stride];
        sum = fma(v, v, sum);
    }
    sums[lane] = sum;
    barrier(CLK_LOCAL_MEM_FENCE);
    for (int t = 32; t; t /= 2) {
        if (lane < t)
            sums[lane] += sums[lane + t];
        barrier(CLK_LOCAL_MEM_FENCE);
    }
    float norm = wan ? 1.f / fmax(sqrt(sums[0]), 1.e-12f) : rsqrt(sums[0] / width + 1.e-5f);
    for (int j = lane; j < width; j += 64) {
        int i = base + j * stride;
        float v = a[i] * norm;
        if (wan)
            v = cast_bf(cast_bf(v, bf) * sqrt((float)width), bf);
        o[i] = cast_bf(v * w[j], bf);
    }
}
__kernel void softmax_rows(__global float *o, __global const float *a, int width, int bf) {
    int row = get_group_id(0) * width, lane = get_local_id(0);
    __local float v[64];
    float x = -INFINITY;
    for (int j = lane; j < width; j += 64)
        x = fmax(x, a[row + j]);
    v[lane] = x;
    barrier(CLK_LOCAL_MEM_FENCE);
    for (int t = 32; t; t /= 2) {
        if (lane < t)
            v[lane] = fmax(v[lane], v[lane + t]);
        barrier(CLK_LOCAL_MEM_FENCE);
    }
    float mx = v[0];
    barrier(CLK_LOCAL_MEM_FENCE);
    x = 0;
    for (int j = lane; j < width; j += 64)
        x += exp(a[row + j] - mx);
    v[lane] = x;
    barrier(CLK_LOCAL_MEM_FENCE);
    for (int t = 32; t; t /= 2) {
        if (lane < t)
            v[lane] += v[lane + t];
        barrier(CLK_LOCAL_MEM_FENCE);
    }
    for (int j = lane; j < width; j += 64)
        o[row + j] = cast_bf(exp(a[row + j] - mx) / v[0], bf);
}
__kernel void convolution(__global float *o, __global const float *a, __global const float *w,
                          __global const float *bias, int4 so, int4 sa, int4 sw, int step, int pad,
                          int bf) {
    int i = get_global_id(0);
    int4 q = coords(i, so);
    float sum = 0;
    for (int c = 0; c < sa.y; c++)
        for (int y = 0; y < sw.z; y++)
            for (int x = 0; x < sw.w; x++) {
                int iy = q.z * step + y - pad, ix = q.w * step + x - pad;
                if (iy >= 0 && ix >= 0 && iy < sa.z && ix < sa.w)
                    sum = fma(a[((q.x * sa.y + c) * sa.z + iy) * sa.w + ix],
                              w[((q.y * sa.y + c) * sw.z + y) * sw.w + x], sum);
            }
    o[i] = cast_bf(cast_bf(sum, bf) + bias[q.y], bf);
}
// Reuse each image sample across four output channels. Each accumulator visits
// input channels and kernel positions in the same order as convolution().
__kernel void convolution3x3(__global float *o, __global const float *a, __global const float *w,
                             __global const float *bias, int4 so, int4 sa, int4 sw, int step, int pad, int bf) {
    int pixel = get_global_id(0), channel = get_global_id(1) * 4;
    int oy = pixel / so.w, ox = pixel % so.w, plane = so.z * so.w;
    int stride = sa.y * 9;
    float4 sum = 0;
    for (int c = 0; c < sa.y; ++c) {
        #pragma unroll
        for (int ky = 0; ky < 3; ++ky) {
            int iy = oy * step + ky - pad;
            if ((uint)iy >= (uint)sa.z) continue;
            #pragma unroll
            for (int kx = 0; kx < 3; ++kx) {
                int ix = ox * step + kx - pad;
                if ((uint)ix >= (uint)sa.w) continue;
                float sample = a[(c * sa.z + iy) * sa.w + ix];
                int wi = channel * stride + c * 9 + ky * 3 + kx;
                float4 weights = (float4)(w[wi], w[wi+stride], w[wi+2*stride], w[wi+3*stride]);
                sum = fma((float4)(sample), weights, sum);
            }
        }
    }
    #pragma unroll
    for (int j = 0; j < 4; ++j)
        o[(channel+j)*plane+pixel] = cast_bf(cast_bf(sum[j], bf) + bias[channel+j], bf);
}
__kernel void vae_patch(__global float *o, __global const float *a, __global const float *neg_mean,
                        __global const float *stddev, int stride) {
    int i = get_global_id(0), p = i / 192, f = i % 192, c = f % 48;
    int y = p / 10 * 2 + f / 96, x = p % 10 * 2 + f / 48 % 2;
    o[i] = x < 19 ? cast_bf(cast_bf(a[(c * 12 + y) * stride + x] + neg_mean[c], 1) / stddev[c], 1) : 0;
}
__kernel void patch(__global float *o, __global const float *a, int width) {
    int i = get_global_id(0), p = i / 192, f = i % 192, c = f % 48, y = p / 10 * 2 + f / 96,
        x = p % 10 * 2 + f / 48 % 2;
    o[i] = x < width ? a[(c * 12 + y) * width + x] : 0;
}
__kernel void pool(__global float *o, __global const float *a, int4 so, int4 sa, int s, int t,
                   int bf) {
    int i = get_global_id(0);
    int4 q = coords(i, so);
    int group = sa.y * t * s * s / so.y;
    float sum = 0;
    for (int j = 0; j < group; j++) {
        int f = q.y * group + j, c = f / (t * s * s), time = f / (s * s) % t, y = f / s % s,
            x = f % s;
        if (time == t - 1)
            sum += a[(c * sa.z + q.z * s + y) * sa.w + q.w * s + x];
    }
    o[i] = cast_bf(sum / group, bf);
}
__kernel void embed(__global float *o, __global const float *a, __global const float *ids,
                    int width) {
    int i = get_global_id(0);
    o[i] = a[(int)ids[i / width] * width + i % width];
}
// Lane-major BF16 fragments for NVIDIA mma.sync.m16n8k16.row.col.
// A tile contains four 16x16 fragments, B contains eight 16x8 fragments.
uint pair_bf(float a, float b) { return (as_uint(a) >> 16) | (as_uint(b) & 0xffff0000u); }
__kernel void pack_mma_a(__global uint4 *dst, __global const float *src, int m, int k) {
    int i = get_global_id(0), lane = i % 32, f = i / 32 % 4, kb = i / 128 % (k / 16);
    int tile = i / (128 * (k / 16)), rows = (m + 63) / 64;
    int row = (tile % rows) * 64 + f * 16 + lane / 4, col = kb * 16 + 2 * (lane % 4);
    src += (tile / rows) * m * k;
    uint4 a = 0;
    if (row < m) {
        a.x = pair_bf(src[row * k + col], src[row * k + col + 1]);
        a.z = pair_bf(src[row * k + col + 8], src[row * k + col + 9]);
    }
    row += 8;
    if (row < m) {
        a.y = pair_bf(src[row * k + col], src[row * k + col + 1]);
        a.w = pair_bf(src[row * k + col + 8], src[row * k + col + 9]);
    }
    dst[i] = a;
}
__kernel void pack_mma_b(__global uint2 *dst, __global const float *src, int k, int n) {
    int i = get_global_id(0), lane = i % 32, f = i / 32 % 8, kb = i / 256 % (k / 16);
    int tile = i / (256 * (k / 16)), cols = n / 64;
    int col = tile % cols * 64 + f * 8 + lane / 4, row = kb * 16 + 2 * (lane % 4);
    src += tile / cols * k * n;
    dst[i] = (uint2)(pair_bf(src[row * n + col], src[(row + 1) * n + col]),
                     pair_bf(src[(row + 8) * n + col], src[(row + 9) * n + col]));
}
// Each warp computes one WM-by-WN output tile. Mode 1 writes the squared ReLU
// result directly in the A-fragment layout for the down projection. Mode 2
// adds the residual after the same BF16 rounding boundary as the eager graph.
__kernel void gemm_mma(__global float *out, __global const uint4 *a, __global const uint2 *b, int m,
                       int k, int n, __global const float *residual, int mode, int split,
                       int stripe) {
    int lane = get_local_id(0) % 32, warp = get_global_id(0) / 32;
    int mt = (m + WM - 1) / WM, nt = n / WN;
    if (warp >= mt * nt)
        return;
    int nc = (warp / (mt * stripe)) * stripe;
    int strip = min(stripe, nt - nc);
    int rem = warp % (mt * stripe);
    int row = (rem / strip) * WM, col = (nc + rem % strip) * WN;
    int z = get_global_id(2), part = get_group_id(1);
    int kb_count = k / 16;
    a += ((z * ((m + 63) / 64) + row / 64) * kb_count) * 128 + lane + (row % 64) / 16 * 32;
    b += ((z * (n / 64) + col / 64) * kb_count) * 256 + lane + (col % 64) / 8 * 32;
    float4 c[WM / 16][WN / 8];
#pragma unroll
    for (int i = 0; i < WM / 16; i++)
        for (int j = 0; j < WN / 8; j++)
            c[i][j] = 0;
    int begin = kb_count * part / split, end = kb_count * (part + 1) / split;
    a += begin * 128;
    b += begin * 256;
#pragma unroll 2
    for (int t = begin; t < end; t++, a += 128, b += 256) {
        uint2 bf[WN / 8];
#pragma unroll
        for (int j = 0; j < WN / 8; j++)
            bf[j] = b[j * 32];
#pragma unroll
        for (int i = 0; i < WM / 16; i++) {
            uint4 af = a[i * 32];
#pragma unroll
            for (int j = 0; j < WN / 8; j++) {
                float4 d = c[i][j];
                uint2 w = bf[j];
                asm("mma.sync.aligned.m16n8k16.row.col.f32.bf16.bf16.f32 {%0,%1,%2,%3}, "
                    "{%4,%5,%6,%7}, {%8,%9}, {%0,%1,%2,%3};"
                    : "+f"(d.x), "+f"(d.y), "+f"(d.z), "+f"(d.w)
                    : "r"(af.x), "r"(af.y), "r"(af.z), "r"(af.w), "r"(w.x), "r"(w.y));
                c[i][j] = d;
            }
        }
    }
    for (int i = 0; i < WM / 16; i++)
        for (int j = 0; j < WN / 8; j++) {
            int r = row + 16 * i + lane / 4, p = col + 8 * j + 2 * (lane % 4);
            float4 d = c[i][j];
            if (split > 1) {
                int off = ((z * split + part) * m + r) * n + p;
                if (r < m)
                    vstore2(d.xy, 0, out + off);
                if (r + 8 < m)
                    vstore2(d.zw, 0, out + off + 8 * n);
            } else if (mode == 1) {
                float4 rr = fmax(
                    (float4)(cast_bf(d.x, 1), cast_bf(d.y, 1), cast_bf(d.z, 1), cast_bf(d.w, 1)),
                    0.f);
                rr = rr * rr;
                int index =
                    (((((z * ((m + 63) / 64) + r / 64) * (n / 16) + p / 16) * 4 + (r % 64) / 16) *
                          32 +
                      lane) *
                         4 +
                     (p % 16) / 8 * 2);
                __global uint *dst = (__global uint *)out + index;
                dst[0] = pair_bf(cast_bf(rr.x, 1), cast_bf(rr.y, 1));
                dst[1] = pair_bf(cast_bf(rr.z, 1), cast_bf(rr.w, 1));
            } else {
                int off = (z * m + r) * n + p;
                if (r < m) {
                    float2 val = (float2)(cast_bf(d.x, 1), cast_bf(d.y, 1));
                    if (mode == 2) {
                        val += vload2(0, residual + off);
                        val = (float2)(cast_bf(val.x, 1), cast_bf(val.y, 1));
                    }
                    vstore2(val, 0, out + off);
                }
                if (r + 8 < m) {
                    off += 8 * n;
                    float2 val = (float2)(cast_bf(d.z, 1), cast_bf(d.w, 1));
                    if (mode == 2) {
                        val += vload2(0, residual + off);
                        val = (float2)(cast_bf(val.x, 1), cast_bf(val.y, 1));
                    }
                    vstore2(val, 0, out + off);
                }
            }
        }
}
inline float4 warp_mma(uint4 a, uint2 b, float4 d) {
    asm("mma.sync.aligned.m16n8k16.row.col.f32.bf16.bf16.f32 {%0,%1,%2,%3}, {%4,%5,%6,%7}, "
        "{%8,%9}, {%0,%1,%2,%3};"
        : "+f"(d.x), "+f"(d.y), "+f"(d.z), "+f"(d.w)
        : "r"(a.x), "r"(a.y), "r"(a.z), "r"(a.w), "r"(b.x), "r"(b.y));
    return d;
}
inline float neighbor(float x, int delta) {
    float y;
    asm("shfl.sync.bfly.b32 %0,%1,%2,31,0xffffffff;" : "=f"(y) : "f"(x), "r"(delta));
    return y;
}
inline float max4(float x) {
    x = fmax(x, neighbor(x, 1));
    return fmax(x, neighbor(x, 2));
}
inline float sum4(float x) {
    x += neighbor(x, 1);
    return x + neighbor(x, 2);
}
inline uint load_pair(__global const float *p) { return pair_bf(p[0], p[1]); }
__kernel void gqa(__global float *o, __global const float *q, __global const float *k,
                  __global const float *v, int rows, int keys) {
    int lane = get_local_id(0), head = get_group_id(1), group = lane / 4, tid = lane % 4;
    int row = get_group_id(0) * 16 + group, col = 2 * tid, kh = head / 2;
    uint4 qa[8];
#pragma unroll
    for (int d = 0; d < 8; d++) {
        int c = d * 16 + col;
        uint4 f = 0;
        if (row < rows) {
            __global const float *p = q + (row * 16 + head) * 128 + c;
            f.x = load_pair(p);
            f.z = load_pair(p + 8);
        }
        if (row + 8 < rows) {
            __global const float *p = q + ((row + 8) * 16 + head) * 128 + c;
            f.y = load_pair(p);
            f.w = load_pair(p + 8);
        }
        qa[d] = f;
    }
    float4 result[16];
    for (int j = 0; j < 16; j++)
        result[j] = 0;
    float2 mx = (float2)(-INFINITY), sum = 0;
    for (int tile = 0; tile < keys; tile += 16) {
        float4 l = 0, r = 0;
#pragma unroll
        for (int d = 0; d < 8; d++) {
            int kr = tile + group, off = (kr * 8 + kh) * 128 + d * 16 + col;
            uint2 b = 0;
            if (kr < keys) {
                b.x = load_pair(k + off);
                b.y = load_pair(k + off + 8);
            }
            l = warp_mma(qa[d], b, l);
            b = 0;
            if (kr + 8 < keys) {
                off += 8 * 8 * 128;
                b.x = load_pair(k + off);
                b.y = load_pair(k + off + 8);
            }
            r = warp_mma(qa[d], b, r);
        }
        l *= 0.08838834764831845f;
        r *= 0.08838834764831845f;
        if (tile + col >= keys)
            l.xz = -INFINITY;
        if (tile + col + 1 >= keys)
            l.yw = -INFINITY;
        if (tile + col + 8 >= keys)
            r.xz = -INFINITY;
        if (tile + col + 9 >= keys)
            r.yw = -INFINITY;
        float2 newmx = fmax(mx, (float2)(max4(fmax(fmax(l.x, l.y), fmax(r.x, r.y))),
                                         max4(fmax(fmax(l.z, l.w), fmax(r.z, r.w)))));
        float2 decay = native_exp(mx - newmx);
        mx = newmx;
        l = native_exp(l - mx.xxyy);
        r = native_exp(r - mx.xxyy);
        sum = sum * decay + (float2)(sum4(l.x + l.y + r.x + r.y), sum4(l.z + l.w + r.z + r.w));
        uint4 p = (uint4)(pair_bf(cast_bf(l.x, 1), cast_bf(l.y, 1)),
                          pair_bf(cast_bf(l.z, 1), cast_bf(l.w, 1)),
                          pair_bf(cast_bf(r.x, 1), cast_bf(r.y, 1)),
                          pair_bf(cast_bf(r.z, 1), cast_bf(r.w, 1)));
#pragma unroll
        for (int j = 0; j < 16; j++) {
            int vr = tile + col, off = (vr * 8 + kh) * 128 + j * 8 + group, stride = 8 * 128;
            float v0 = vr < keys ? v[off] : 0, v1 = vr + 1 < keys ? v[off + stride] : 0;
            float v8 = vr + 8 < keys ? v[off + 8 * stride] : 0,
                  v9 = vr + 9 < keys ? v[off + 9 * stride] : 0;
            result[j] =
                warp_mma(p, (uint2)(pair_bf(v0, v1), pair_bf(v8, v9)), result[j] * decay.xxyy);
        }
    }
    for (int j = 0; j < 16; j++) {
        float4 d = result[j] / sum.xxyy;
        int off = (row * 16 + head) * 128 + j * 8 + col;
        if (row < rows) {
            o[off] = cast_bf(d.x, 1);
            o[off + 1] = cast_bf(d.y, 1);
        }
        if (row + 8 < rows) {
            off += 8 * 16 * 128;
            o[off] = cast_bf(d.z, 1);
            o[off + 1] = cast_bf(d.w, 1);
        }
    }
}
__kernel void norm_rotary(__global float *o, __global const float *x, __global const float *w,
                          __global const float *cs, __global const float *sn, int heads) {
    int row = get_group_id(0), lane = get_local_id(0), base = row * 128, rot = row / heads * 128;
    float lo = x[base + lane], hi = x[base + lane + 64];
    __local float sums[64];
    sums[lane] = lo * lo + hi * hi;
    barrier(CLK_LOCAL_MEM_FENCE);
    for (int t = 32; t; t /= 2) {
        if (lane < t)
            sums[lane] += sums[lane + t];
        barrier(CLK_LOCAL_MEM_FENCE);
    }
    float inv = rsqrt(sums[0] / 128.f + 1.e-5f);
    lo = cast_bf(lo * inv * w[lane], 1);
    hi = cast_bf(hi * inv * w[lane + 64], 1);
    o[base + lane] = cast_bf(cast_bf(lo * cs[rot + lane], 1) + cast_bf(-hi * sn[rot + lane], 1), 1);
    o[base + lane + 64] =
        cast_bf(cast_bf(hi * cs[rot + lane + 64], 1) + cast_bf(lo * sn[rot + lane + 64], 1), 1);
}
__kernel void relu_squared(__global float *o, __global const float *a) {
    int i = get_global_id(0);
    float x = fmax(0.f, a[i]);
    o[i] = cast_bf(x * x, 1);
}
__kernel void reduce_gemm(__global float *o, __global const float *part,
                          __global const float *residual, int count, int pieces, int mode) {
    int i = get_global_id(0);
    float val = 0;
    for (int j = 0; j < pieces; j++)
        val += part[j * count + i];
    val = cast_bf(val, 1);
    o[i] = mode == 2 ? cast_bf(val + residual[i], 1) : val;
}

inline uint pair16(ushort a, ushort b) { return ((uint)a) | (((uint)b) << 16); }
inline uint read16(__global const ushort *p) { return as_uint(vload2(0, p)); }
inline ushort bf_bits(float x) { return (ushort)(as_uint(cast_bf(x, 1)) >> 16); }
__kernel void dual_rope(__global ushort *o, __global const float *x, __global const float *qw,
                        __global const float *kw, __global const float *cp,
                        __global const float *sp, __global const float *cn,
                        __global const float *sn, int rows) {
    int i = get_group_id(0), r = i / 32, h = i % 32, lane = get_local_id(0), base = i * 128,
        rot = r % rows * 128 + lane;
    float lo = x[base + lane], hi = x[base + lane + 64];
    __local float sums[64];
    if (h < 24) {
        __global const float *w = h < 16 ? qw : kw;
        __global const float *cs = r < rows ? cp : cn;
        __global const float *si = r < rows ? sp : sn;

        sums[lane] = lo * lo + hi * hi;
        barrier(CLK_LOCAL_MEM_FENCE);
        for (int t = 32; t; t /= 2) {
            if (lane < t)
                sums[lane] += sums[lane + t];
            barrier(CLK_LOCAL_MEM_FENCE);
        }
        float inv = rsqrt(sums[0] / 128.f + 1.e-5f);
        lo = cast_bf(lo * inv * w[lane], 1);
        hi = cast_bf(hi * inv * w[lane + 64], 1);
        o[base + lane] = bf_bits(cast_bf(lo * cs[rot], 1) + cast_bf(-hi * si[rot], 1));
        o[base + lane + 64] =
            bf_bits(cast_bf(hi * cs[rot + 64], 1) + cast_bf(lo * si[rot + 64], 1));
    } else {
        o[base + lane] = bf_bits(lo);
        o[base + lane + 64] = bf_bits(hi);
    }
}
// One warp handles 16 query rows for one head and one guidance branch.
// Maintain a running row maximum and softmax denominator over 16-key tiles.
__kernel void dual_gqa(__global float *o, __global const ushort *q, __global const uint2 *packed,
                       int rows, int pos, int neg, int tiles) {
    int branch = get_group_id(2), text = branch ? neg : pos, keys = text + rows;

    q += branch * rows * 4096;
    o += branch * rows * 2048;
    int lane = get_local_id(0), head = get_group_id(1), group = lane / 4, tid = lane % 4;
    int row = get_group_id(0) * 16 + group, col = 2 * tid, kh = head / 2;
    uint4 qa[8];
#pragma unroll
    for (int d = 0; d < 8; d++) {
        int c = d * 16 + col;
        uint4 f = 0;
        if (row < rows) {
            __global const ushort *p = q + (row * 32 + head) * 128 + c;
            f.x = read16(p);
            f.z = read16(p + 8);
        }
        if (row + 8 < rows) {
            __global const ushort *p = q + ((row + 8) * 32 + head) * 128 + c;
            f.y = read16(p);
            f.w = read16(p + 8);
        }
        qa[d] = f;
    }
    float4 result[16];
    for (int j = 0; j < 16; j++)
        result[j] = 0;
    float2 mx = (float2)(-INFINITY), sum = 0;
    for (int tile = 0; tile < keys; tile += 16) {
        __global const uint2 *kv = packed + ((branch * 8 + kh) * tiles + tile / 16) * 1024 + lane;
        float4 l = 0, r = 0;
#pragma unroll
        for (int d = 0; d < 8; d++) {
            l = warp_mma(qa[d], kv[d * 64], l);
            r = warp_mma(qa[d], kv[d * 64 + 32], r);
        }
        l *= 0.08838834764831845f;
        r *= 0.08838834764831845f;
        if (tile + col >= keys)
            l.xz = -INFINITY;
        if (tile + col + 1 >= keys)
            l.yw = -INFINITY;
        if (tile + col + 8 >= keys)
            r.xz = -INFINITY;
        if (tile + col + 9 >= keys)
            r.yw = -INFINITY;
        float2 newmx = fmax(mx, (float2)(max4(fmax(fmax(l.x, l.y), fmax(r.x, r.y))),
                                         max4(fmax(fmax(l.z, l.w), fmax(r.z, r.w)))));
        float2 decay = native_exp(mx - newmx);
        mx = newmx;
        l = native_exp(l - mx.xxyy);
        r = native_exp(r - mx.xxyy);
        sum = sum * decay + (float2)(sum4(l.x + l.y + r.x + r.y), sum4(l.z + l.w + r.z + r.w));
        uint4 p = (uint4)(pair_bf(cast_bf(l.x, 1), cast_bf(l.y, 1)),
                          pair_bf(cast_bf(l.z, 1), cast_bf(l.w, 1)),
                          pair_bf(cast_bf(r.x, 1), cast_bf(r.y, 1)),
                          pair_bf(cast_bf(r.z, 1), cast_bf(r.w, 1)));
#pragma unroll
        for (int j = 0; j < 16; j++) {
            result[j] = warp_mma(p, kv[(16 + j) * 32], result[j] * decay.xxyy);
        }
    }
    for (int j = 0; j < 16; j++) {
        float4 d = result[j] / sum.xxyy;
        int off = (row * 16 + head) * 128 + j * 8 + col;
        if (row < rows) {
            o[off] = cast_bf(d.x, 1);
            o[off + 1] = cast_bf(d.y, 1);
        }
        if (row + 8 < rows) {
            off += 8 * 16 * 128;
            o[off] = cast_bf(d.z, 1);
            o[off + 1] = cast_bf(d.w, 1);
        }
    }
}

// Each 16-token tile contains 16 K fragments followed by 16 V fragments.
// All query warps for that KV head reuse the same coalesced representation.
__kernel void pack_kv(__global uint2 *out, __global const ushort *gen, __global const float *kp,
                      __global const float *vp, __global const float *kn, __global const float *vn,
                      int rows, int pos, int neg, int tiles) {
    int i = get_global_id(0), lane = i % 32, f = i / 32 % 32, tile = i / 1024 % tiles,
        h = i / (1024 * tiles) % 8, branch = i / (8192 * tiles);
    int text = branch ? neg : pos;
    int group = lane / 4, tid = lane % 4;
    gen += branch * rows * 4096;
    __global const float *k = branch ? kn : kp;
    __global const float *v = branch ? vn : vp;
    uint2 result = 0;
    if (f < 16) {
        int y = tile * 16 + (f % 2) * 8 + group, off = (f / 2) * 16 + tid * 2;
        if (y < text) {
            __global const float *src = k + (y * 8 + h) * 128 + off;
            result = (uint2)(load_pair(src), load_pair(src + 8));
        } else if (y < text + rows) {
            __global const ushort *src = gen + ((y - text) * 32 + 16 + h) * 128 + off;
            result = (uint2)(read16(src), read16(src + 8));
        }
    } else {
        ushort vals[4];
        int off = (f - 16) * 8 + group;
        for (int j = 0; j < 4; j++) {
            int y = tile * 16 + 2 * tid + (j / 2) * 8 + j % 2;
            vals[j] = y < text          ? (ushort)(as_uint(v[(y * 8 + h) * 128 + off]) >> 16)
                      : y < text + rows ? gen[((y - text) * 32 + 24 + h) * 128 + off]
                                        : 0;
        }
        result = (uint2)(pair16(vals[0], vals[1]), pair16(vals[2], vals[3]));
    }
    out[i] = result;
}
__kernel void norm_mma_a(__global uint *o, __global const float *x, __global const float *weight,
                         int rows, int width) {
    int row = get_group_id(0), lane = get_local_id(0);
    __local float sums[128];
    float sum = 0;
    if (row < rows)
        for (int i = lane; i < width; i += 128) {
            float v = x[row * width + i];
            sum = fma(v, v, sum);
        }
    sums[lane] = sum;
    barrier(CLK_LOCAL_MEM_FENCE);
    for (int t = 64; t; t /= 2) {
        if (lane < t)
            sums[lane] += sums[lane + t];
        barrier(CLK_LOCAL_MEM_FENCE);
    }
    float inv = rsqrt(sums[0] / width + 1.e-5f);
    for (int pair = lane; pair < width / 2; pair += 128) {
        int c = 2 * pair, slot = ((row / 64 * (width / 16) + c / 16) * 4 + row % 64 / 16) * 32 +
                                 (row % 8) * 4 + (pair % 4);
        int reg = (c % 16) / 8 * 2 + (row % 16) / 8;
        float a = 0, b = 0;
        if (row < rows) {
            a = x[row * width + c] * inv * weight[c];
            b = x[row * width + c + 1] * inv * weight[c + 1];
        }
        o[slot * 4 + reg] = pair_bf(cast_bf(a, 1), cast_bf(b, 1));
    }
}
