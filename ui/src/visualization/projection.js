const vertexSource = `
attribute vec3 aPosition;
attribute float aSeed;
attribute float aSize;
attribute float aLayer;
uniform float uTime;
uniform float uPhase;
uniform float uSwirlPhase;
uniform float uSignal;
uniform float uSpeechPulse;
uniform float uMode;
uniform float uProjection;
uniform float uOpacity;
uniform float uWake;
uniform float uPixelRatio;
uniform float uAspect;
uniform float uCorePass;
uniform float uModern;
uniform float uLight;
uniform float uBrightness;
uniform float uCoreBrightness;
uniform float uCursorResponse;
uniform vec2 uPointer;
varying vec3 vColor;
varying float vAlpha;
varying float vPointMode;

float hash31(vec3 p) {
  p = fract(p * 0.1031);
  p += dot(p, p.yxz + 33.33);
  return fract((p.x + p.y) * p.z);
}
float noise3(vec3 p) {
  vec3 i = floor(p);
  vec3 f = fract(p);
  f = f * f * (3.0 - 2.0 * f);
  float n000 = hash31(i + vec3(0.0,0.0,0.0));
  float n100 = hash31(i + vec3(1.0,0.0,0.0));
  float n010 = hash31(i + vec3(0.0,1.0,0.0));
  float n110 = hash31(i + vec3(1.0,1.0,0.0));
  float n001 = hash31(i + vec3(0.0,0.0,1.0));
  float n101 = hash31(i + vec3(1.0,0.0,1.0));
  float n011 = hash31(i + vec3(0.0,1.0,1.0));
  float n111 = hash31(i + vec3(1.0,1.0,1.0));
  float x00 = mix(n000, n100, f.x);
  float x10 = mix(n010, n110, f.x);
  float x01 = mix(n001, n101, f.x);
  float x11 = mix(n011, n111, f.x);
  return mix(mix(x00, x10, f.y), mix(x01, x11, f.y), f.z);
}
float fbm3(vec3 p) {
  float v = 0.0;
  v += 0.55 * noise3(p);
  v += 0.30 * noise3(p * 2.13 + vec3(4.1, -2.7, 1.9));
  v += 0.15 * noise3(p * 4.41 + vec3(-3.2, 5.4, -1.3));
  return v;
}
vec3 rotate3(vec3 p, vec3 angles) {
  float cx=cos(angles.x), sx=sin(angles.x);
  float cy=cos(angles.y), sy=sin(angles.y);
  float cz=cos(angles.z), sz=sin(angles.z);
  p = vec3(p.x, p.y*cx-p.z*sx, p.y*sx+p.z*cx);
  p = vec3(p.x*cy+p.z*sy, p.y, -p.x*sy+p.z*cy);
  return vec3(p.x*cz-p.y*sz, p.x*sz+p.y*cz, p.z);
}
void main() {
  float isCore = uCorePass;
  float radius = length(aPosition);
  float thinking = smoothstep(2.35, 3.45, uMode) * (1.0 - smoothstep(3.55, 4.15, uMode));
  float listening = smoothstep(1.25, 2.0, uMode) * (1.0 - smoothstep(2.0, 2.65, uMode));
  float speaking = smoothstep(3.45, 4.25, uMode) * (1.0 - smoothstep(4.55, 5.0, uMode));
  float errorMode = smoothstep(4.65, 5.35, uMode);
  float time = uTime;
  vec3 p = aPosition;
  vec3 normP = radius > 0.001 ? p / radius : vec3(0.0, 1.0, 0.0);

  // Layer classification:
  // 0..3: Concentric spherical shells
  // 4, 5, 6: Jarvis precision gyroscope gimbal rings (visible only when uProjection < 0.5)
  float isGimbal = step(3.8, aLayer);
  float gimbalIndex = clamp(aLayer - 4.0, 0.0, 2.0);

  // Dual-octave fluid turbulence & organic surface harmonics
  float fieldA = fbm3(p * 2.85 + vec3(time*0.13, -time*0.10, time*0.09));
  float fieldB = noise3(p * 5.6 - vec3(time*0.19, time*0.14, -time*0.16));

  // Voice reactivity: spherical acoustic wave + radial syllable expansion
  float vocalWave = sin(radius * 11.0 - time * 8.5 + normP.y * 5.0) * uSignal * (listening * 0.028 + speaking * 0.065);
  float eqBand = sin(abs(normP.y) * 9.42 - time * 6.0) * uSpeechPulse * speaking * 0.055;
  float harmonicWave = sin(normP.y * 7.0 + uPhase * 5.5 + aLayer * 1.4) * cos(normP.x * 6.0 - uPhase * 4.2) * (0.010 + thinking * 0.020 + speaking * 0.032 * uSignal);

  float deform;
  if (uProjection < 0.5) {
    // JARVIS: crisp architectural hologram with precision rings & clean acoustic resonance
    if (isGimbal > 0.5) {
      // Gimbal rings stay geometrically crisp and expand subtly with voice energy
      deform = (aSeed - 0.5) * 0.006 + uSpeechPulse * speaking * 0.042 + sin(atan(p.z, p.x) * 6.0 + time * 3.2) * uSignal * speaking * 0.016;
    } else {
      // Jarvis inner matrix: structured geometric precision + clean radial voice pulse
      deform = (fieldA - 0.5) * 0.038 + (aSeed - 0.5) * 0.014 + vocalWave * 0.85 + eqBand;
    }
  } else {
    // ULTRON: organic neural consciousness with deep synaptic folds
    deform = (fieldA - 0.5) * 0.25 + (fieldB - 0.5) * 0.085 + (aSeed - 0.5) * 0.075;
    deform += sin(p.x*4.6 + fieldA*5.4 + uPhase*1.4) * 0.028;
    deform += vocalWave * 1.35 + harmonicWave * 1.5 + eqBand * 1.15;
  }

  float breath = 0.5 + 0.5*sin(time*0.82 + aLayer*0.68 + aSeed*0.28);
  float wakeWave = uWake * sin(radius * 9.0 - uWake * 7.0) * 0.075;

  // Radial voice expansion: inner core expands more strongly on syllables, outer shells follow smoothly
  float layerVoiceWeight = isGimbal > 0.5 ? (0.55 + gimbalIndex * 0.18) : mix(1.35, 0.75, clamp(aLayer / 3.0, 0.0, 1.0));
  float voiceExpand = (uSignal * (listening * 0.045 + speaking * 0.095) + uSpeechPulse * speaking * 0.065) * layerVoiceWeight;
  float pulse = 1.0 + voiceExpand + wakeWave - uWake * 0.025;

  float radiusScale = 1.0 + deform + breath*0.010;
  if (radius > 0.001) {
    p *= radiusScale * pulse;
    // Smooth integrated swirl angle (never jumps on state transitions)
    float swirlDir = isGimbal > 0.5 ? (gimbalIndex == 1.0 ? -1.0 : 1.0) : 1.0;
    float swirlAngle = uSwirlPhase * swirlDir * (1.15 - min(1.1, radius) * 0.45) * (0.65 + 0.35 * sin(uPhase * 2.2 + aLayer));
    float cs = cos(swirlAngle), ss = sin(swirlAngle);
    p.xz = mat2(cs, -ss, ss, cs) * p.xz;
  }

  // Rotation angles use monotonically integrated uPhase so state changes never cause angular jumps!
  vec3 angles;
  if (uProjection < 0.5 && isGimbal > 0.5) {
    // Independent 3-axis gyroscope rotations for Jarvis orbital rings
    if (gimbalIndex < 0.5) {
      angles = vec3(0.42 + uPhase * 0.52, -0.18 + uPhase * 0.88, 0.25 + uPhase * 0.24);
    } else if (gimbalIndex < 1.5) {
      angles = vec3(-0.55 - uPhase * 0.68, 0.34 - uPhase * 0.44, -0.38 + uPhase * 0.62);
    } else {
      angles = vec3(0.28 + uPhase * 0.36, -0.62 + uPhase * 0.58, 0.72 - uPhase * 0.78);
    }
  } else {
    float shellDir = (abs(aLayer - 1.0) < 0.2 || abs(aLayer - 3.0) < 0.2) ? -0.82 : 1.0;
    float shellSpeed = (0.58 + min(aLayer, 3.0) * 0.21) * shellDir;
    angles = vec3(
      0.38 + uPhase * (0.26 + min(aLayer, 3.0)*0.055),
      -0.24 + uPhase * (0.21 + min(aLayer, 3.0)*0.12),
      0.31 + uPhase * (0.12 + min(aLayer, 3.0)*0.09)
    );
    if (uProjection > 0.5) angles *= vec3(0.76, 1.08, -0.88);
    angles *= shellSpeed;
  }

  // Interactive 3D tilt toward pointer
  float tiltFactor = isGimbal > 0.5 ? 1.15 : (0.6 + min(aLayer, 3.0) * 0.15);
  angles.x += uPointer.y * uCursorResponse * 0.18 * tiltFactor;
  angles.y += uPointer.x * uCursorResponse * 0.22 * tiltFactor;

  p = rotate3(p, angles);
  if (isCore > 0.5) p = aPosition * (1.0 + uSignal*0.18 + uSpeechPulse*speaking*0.16 + uWake*0.14);

  float perspective = 2.46 / (3.72 - p.z);
  vec2 projected = p.xy * perspective;
  projected.x *= uAspect;
  projected += uPointer * uCursorResponse * 0.032 * (0.65 + min(aLayer, 3.0)*0.15) * perspective;
  float glitch = (noise3(vec3(floor(uTime*24.0), aSeed*17.0, 1.0))-0.5) * errorMode * 0.052;
  projected.x += glitch;
  gl_Position = vec4(projected, p.z*0.18, 1.0);

  float depthScale = 3.72 / max(1.45, 3.72-p.z);
  // Traveling neural/data pulse using smooth uPhase
  float synapticWave = pow(max(0.0, sin(aSeed * 18.8 + uPhase * 7.5 + p.y * 3.2 - p.x * 2.4)), 6.0);
  // Radial acoustic wave lighting up shells from core outward when speaking
  float voiceWave = speaking * uSignal * (0.5 + 0.5 * sin(radius * 10.0 - time * 11.0));
  float dynamicSize = aSize * (1.0 + synapticWave * 0.38 + uSignal * speaking * 0.34 + voiceWave * 0.25);
  gl_PointSize = isCore > 0.5 ? (94.0 + uSignal * 34.0 + uSpeechPulse * speaking * 24.0 + uWake * 26.0)*uPixelRatio : clamp(dynamicSize*uPixelRatio*depthScale, 1.2, 16.0*uPixelRatio);

  vec3 gold = vec3(1.0, 0.49, 0.14);
  vec3 goldLight = vec3(1.0, 0.90, 0.60);
  vec3 goldRim = vec3(1.0, 0.72, 0.30);
  // Subtle warm cyan-amber accent on Jarvis outer gimbal ring for MCU authenticity
  if (uProjection < 0.5 && isGimbal > 0.5 && gimbalIndex > 1.5) {
    gold = mix(gold, vec3(1.0, 0.64, 0.24), 0.55);
  }
  vec3 blue = vec3(0.08, 0.76, 1.0);
  vec3 blueLight = vec3(0.72, 0.98, 1.0);
  vec3 blueRim = vec3(0.38, 0.52, 1.0);

  vec3 base = mix(gold, blue, uProjection);
  vec3 highlight = mix(goldLight, blueLight, uProjection);
  vec3 rimTint = mix(goldRim, blueRim, uProjection);

  vec3 neutralBase = mix(vec3(0.72,0.76,0.80), vec3(0.24,0.30,0.35), uLight);
  vec3 neutralHighlight = mix(vec3(0.99,1.0,1.0), vec3(0.54,0.61,0.67), uLight);
  base = mix(base, neutralBase, uModern);
  highlight = mix(highlight, neutralHighlight, uModern);
  rimTint = mix(rimTint, neutralHighlight, uModern);

  float centerGlow = exp(-radius*3.0) * 0.78;
  vec3 viewDir = vec3(0.0, 0.0, 1.0);
  vec3 worldNormal = normalize(p + vec3(0.0001));
  float illumination = 0.42 + 0.46*max(0.0, dot(worldNormal, normalize(vec3(-0.35,0.52,1.0))));
  float fresnel = pow(1.0 - abs(dot(worldNormal, viewDir)), 2.4) * 0.55;
  float sparkle = 0.46 + 0.54*pow(aSeed, 4.2) + synapticWave * 0.48;
  float lightMix = clamp(centerGlow + uWake*0.38 + uSignal*(listening*0.26 + speaking*0.46) + voiceWave*0.28 + synapticWave*0.30, 0.0, 1.0);

  vColor = mix(base * illumination * sparkle + rimTint * fresnel, highlight, lightMix);
  if (isCore > 0.5) {
    vColor = mix(highlight, vec3(1.0), 0.38) * uCoreBrightness;
  }
  float voiceLight = 1.0 + uSignal*(listening*0.18 + speaking*0.36) + uSpeechPulse*speaking*0.22;
  float slowBreath = 0.955 + breath*0.075;
  vColor *= uBrightness * mix(1.0,1.12,uModern) * mix(1.0,1.07,uModern*uProjection) * voiceLight * slowBreath;
  vec3 errorTint = mix(vec3(1.0,0.16,0.10), vec3(0.88,0.28,1.0), uProjection);
  vColor = mix(vColor, errorTint, errorMode * (0.72 + 0.24*noise3(p*15.0+time*4.0)));

  float front = smoothstep(-0.95, 0.72, p.z);
  float shellOpacity = 0.38 + front*0.62;
  float layerOpacity = isGimbal > 0.5 ? 0.92 : mix(0.70, 1.0, clamp(aLayer/3.0,0.0,1.0));
  // Hide gimbal rings cleanly in Ultron mode so Ultron stays 100% pure organic consciousness
  float gimbalVisibility = isGimbal > 0.5 ? (1.0 - uProjection) : 1.0;
  float wireVertex = 1.0 - smoothstep(1.0,1.4,aSize);
  float wireStyle = mix(1.0, isGimbal > 0.5 ? 0.38 : 0.14, uModern);
  float pulseBoost = 1.0 + synapticWave * 0.35 + voiceWave * 0.30;
  vAlpha = (isCore > 0.5 ? 1.0 : (0.48 + aSeed*0.52) * shellOpacity * layerOpacity * pulseBoost * mix(1.0,wireStyle,wireVertex)) * uOpacity * gimbalVisibility * slowBreath;
  vPointMode = isCore > 0.5 ? 2.0 : 0.0;
}`;

const fragmentSource = `
precision mediump float;
varying vec3 vColor;
varying float vAlpha;
varying float vPointMode;
uniform float uPointMode;
uniform highp float uCorePass;
void main() {
  if (vAlpha < 0.003) discard;
  float alpha = vAlpha;
  if (uCorePass > 0.5) {
    vec2 p = gl_PointCoord - 0.5;
    float r = length(p) * 2.0;
    float outerAura = exp(-r*3.2) * 0.42;
    float halo = exp(-r*6.2) * 0.65;
    float center = exp(-r*r*36.0) * 0.75;
    alpha *= clamp(outerAura + halo + center, 0.0, 1.0);
  } else if (uPointMode > 0.5) {
    vec2 p = gl_PointCoord - 0.5;
    float r = length(p) * 2.0;
    float halo = exp(-r*5.4);
    float core = exp(-r*r*18.0);
    float pin = 1.0 - smoothstep(0.02, 0.44, r);
    alpha *= clamp(halo*0.52 + core*0.42 + pin*0.78, 0.0, 1.0);
  }
  gl_FragColor = vec4(vColor * alpha, alpha);
}`;

const STATE_INDEX = {
  Disabled: 0,
  Standby: 0,
  SpeechDetected: 0.55,
  WakeScanning: 0.85,
  WakeConfirmed: 1,
  CapturingQuery: 2,
  Finalizing: 2.5,
  Thinking: 3,
  Speaking: 4,
  Training: 2,
  DeviceError: 5,
};
const QUALITY = { ultra: 7600, high: 6000, medium: 4200, eco: 2400, auto: 6000 };
const FLOATS_PER_VERTEX = 6;
const STRIDE = FLOATS_PER_VERTEX * 4;

function compileShader(gl, type, source) {
  const shader = gl.createShader(type);
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const info = gl.getShaderInfoLog(shader);
    gl.deleteShader(shader);
    throw new Error(info || 'Shader compile failed');
  }
  return shader;
}
function makeProgram(gl) {
  const program = gl.createProgram();
  gl.attachShader(program, compileShader(gl, gl.VERTEX_SHADER, vertexSource));
  gl.attachShader(program, compileShader(gl, gl.FRAGMENT_SHADER, fragmentSource));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program) || 'Program link failed');
  return program;
}

function makeRandom(seed) {
  let n = seed >>> 0;
  return () => {
    n = (n * 1664525 + 1013904223) >>> 0;
    return n / 4294967296;
  };
}

function createPointGeometry() {
  const random = makeRandom(0x51f15e);
  const shells = [
    { radius: 0.96, count: 1950, layer: 0 },
    { radius: 0.78, count: 1500, layer: 1 },
    { radius: 0.59, count: 1100, layer: 2 },
    { radius: 0.37, count: 820, layer: 3 },
  ];
  const gimbalRingCount = 1380; // Jarvis precision gyroscope rings &刻度 ticks
  const ringCount = 380;
  const debrisCount = 460;

  const groups = shells.map((shell) => {
    const data = new Float32Array(shell.count * FLOATS_PER_VERTEX);
    const goldenAngle = Math.PI * (3 - Math.sqrt(5));
    let offset = 0;
    for (let i = 0; i < shell.count; i++) {
      const y = 1 - 2 * (i + 0.5) / shell.count;
      const radial = Math.sqrt(Math.max(0, 1 - y*y));
      const angle = i * goldenAngle;
      const radius = shell.radius + (random() - 0.5) * (shell.layer === 0 ? 0.024 : 0.018);
      data[offset++] = Math.cos(angle) * radial * radius;
      data[offset++] = y * radius;
      data[offset++] = Math.sin(angle) * radial * radius;
      data[offset++] = random();
      data[offset++] = 3.0 + random() * (shell.layer === 0 ? 4.2 : 4.1);
      data[offset++] = shell.layer;
    }
    return data;
  });

  // Jarvis-exclusive 3-axis gyroscope gimbal rings (layers 4, 5, 6)
  const gimbals = new Float32Array(gimbalRingCount * FLOATS_PER_VERTEX);
  let gimbalOffset = 0;
  const gimbalConfigs = [
    { radius: 1.06, layer: 4, tiltX: 0.32, tiltZ: -0.18, width: 0.032 },
    { radius: 1.15, layer: 5, tiltX: -0.58, tiltZ: 0.42, width: 0.026 },
    { radius: 1.24, layer: 6, tiltX: 0.85, tiltZ: 0.64, width: 0.022 },
  ];
  const perGimbal = Math.floor(gimbalRingCount / gimbalConfigs.length);
  for (let g = 0; g < gimbalConfigs.length; g++) {
    const cfg = gimbalConfigs[g];
    const cx = Math.cos(cfg.tiltX), sx = Math.sin(cfg.tiltX);
    const cz = Math.cos(cfg.tiltZ), sz = Math.sin(cfg.tiltZ);
    for (let i = 0; i < perGimbal; i++) {
      const angle = (i / perGimbal) * Math.PI * 2;
      // Clustered telemetry nodes & fine graduation ticks along the ring
      const isCluster = (i % 12 < 3);
      const rOffset = isCluster ? ((i % 3 - 1) * 0.022) : (random() - 0.5) * 0.008;
      const r = cfg.radius + rOffset;
      let x = Math.cos(angle) * r;
      let y = (random() - 0.5) * cfg.width;
      let z = Math.sin(angle) * r;
      // Apply base tilt
      const y1 = y * cx - z * sx;
      const z1 = y * sx + z * cx;
      const x2 = x * cz - y1 * sz;
      const y2 = x * sz + y1 * cz;
      gimbals[gimbalOffset++] = x2;
      gimbals[gimbalOffset++] = y2;
      gimbals[gimbalOffset++] = z1;
      gimbals[gimbalOffset++] = isCluster ? 0.92 : random() * 0.85;
      gimbals[gimbalOffset++] = isCluster ? 4.8 + random() * 2.6 : 2.6 + random() * 2.4;
      gimbals[gimbalOffset++] = cfg.layer;
    }
  }

  // Subtle internal orbital streams
  const rings = new Float32Array(ringCount * FLOATS_PER_VERTEX);
  let ringOffset = 0;
  for (let i = 0; i < ringCount; i++) {
    const t = (i / ringCount) * Math.PI * 2;
    const band = i % 3;
    const r = (band === 0 ? 1.02 : band === 1 ? 0.86 : 0.68) + (random() - 0.5) * 0.022;
    const tilt = band === 0 ? 0.22 : band === 1 ? -0.48 : 0.85;
    const x = Math.cos(t) * r;
    const z = Math.sin(t) * r;
    const y = (random() - 0.5) * 0.032;
    const cy = Math.cos(tilt), sy = Math.sin(tilt);
    rings[ringOffset++] = x;
    rings[ringOffset++] = y * cy - z * sy;
    rings[ringOffset++] = y * sy + z * cy;
    rings[ringOffset++] = random();
    rings[ringOffset++] = 2.8 + random() * 3.6;
    rings[ringOffset++] = band + 0.35;
  }

  const debris = new Float32Array(debrisCount * FLOATS_PER_VERTEX);
  const goldenAngle = Math.PI * (3 - Math.sqrt(5));
  let debrisOffset = 0;
  for (let i = 0; i < debrisCount; i++) {
    const y = 1 - 2 * (i + 0.5) / debrisCount;
    const radial = Math.sqrt(Math.max(0, 1-y*y));
    const angle = i * goldenAngle * 1.31;
    const radius = 1.02 + random() * 0.24;
    debris[debrisOffset++] = Math.cos(angle) * radial * radius;
    debris[debrisOffset++] = y * radius;
    debris[debrisOffset++] = Math.sin(angle) * radial * radius;
    debris[debrisOffset++] = random();
    debris[debrisOffset++] = 3.5 + random() * 5.0;
    debris[debrisOffset++] = 0.45 + random() * 0.5;
  }

  const total = shells.reduce((sum, item) => sum + item.count, 0) + gimbalRingCount + ringCount + debrisCount;
  const data = new Float32Array(total * FLOATS_PER_VERTEX);
  let offset = 0;
  const max = Math.max(...shells.map((item) => item.count), gimbalRingCount, ringCount, debrisCount);
  for (let i = 0; i < max; i++) {
    for (let group = 0; group < groups.length; group++) {
      if (i >= shells[group].count) continue;
      const source = i * FLOATS_PER_VERTEX;
      data.set(groups[group].subarray(source, source + FLOATS_PER_VERTEX), offset);
      offset += FLOATS_PER_VERTEX;
    }
    if (i < gimbalRingCount) {
      const source = i * FLOATS_PER_VERTEX;
      data.set(gimbals.subarray(source, source + FLOATS_PER_VERTEX), offset);
      offset += FLOATS_PER_VERTEX;
    }
    if (i < ringCount) {
      const source = i * FLOATS_PER_VERTEX;
      data.set(rings.subarray(source, source + FLOATS_PER_VERTEX), offset);
      offset += FLOATS_PER_VERTEX;
    }
    if (i < debrisCount) {
      const source = i * FLOATS_PER_VERTEX;
      data.set(debris.subarray(source, source + FLOATS_PER_VERTEX), offset);
      offset += FLOATS_PER_VERTEX;
    }
  }
  return { data, count: total };
}

function createWireGeometry() {
  const vertices = [];
  const shells = [0.96, 0.78, 0.59, 0.37];
  const latitudes = 15;
  const longitudeSteps = 56;
  const longitudeCount = 22;
  const line = (ax, ay, az, bx, by, bz, layer, seed) => {
    vertices.push(ax, ay, az, seed, 0.8, layer, bx, by, bz, seed, 0.8, layer);
  };
  shells.forEach((radius, shellIndex) => {
    const layer = shellIndex;
    const latLimit = shellIndex === 3 ? 9 : latitudes;
    for (let latIndex = 1; latIndex < latLimit; latIndex++) {
      const phi = -Math.PI/2 + Math.PI * latIndex / latLimit;
      const ringRadius = Math.cos(phi) * radius;
      const z = Math.sin(phi) * radius;
      for (let step = 0; step < longitudeSteps; step++) {
        if (shellIndex >= 2 && step % 7 === 0) continue;
        const a0 = step / longitudeSteps * Math.PI * 2;
        const a1 = (step + 1) / longitudeSteps * Math.PI * 2;
        line(Math.cos(a0)*ringRadius, Math.sin(a0)*ringRadius, z,
          Math.cos(a1)*ringRadius, Math.sin(a1)*ringRadius, z, layer, (latIndex*0.17+step*0.013)%1);
      }
    }
    const meridianSteps = 32;
    const mCount = shellIndex === 3 ? 12 : longitudeCount;
    for (let meridian = 0; meridian < mCount; meridian++) {
      const theta = meridian / mCount * Math.PI * 2;
      for (let step = 0; step < meridianSteps; step++) {
        if (shellIndex === 1 && step % 6 === 0) continue;
        const p0 = -Math.PI/2 + step / meridianSteps * Math.PI;
        const p1 = -Math.PI/2 + (step + 1) / meridianSteps * Math.PI;
        line(Math.cos(p0)*Math.cos(theta)*radius, Math.cos(p0)*Math.sin(theta)*radius, Math.sin(p0)*radius,
          Math.cos(p1)*Math.cos(theta)*radius, Math.cos(p1)*Math.sin(theta)*radius, Math.sin(p1)*radius, layer, (meridian*0.07+step*0.01)%1);
      }
    }
  });

  // Jarvis architectural gyroscope wire arcs & precision radial ticks (layers 4, 5, 6)
  const gimbalArcs = [
    { radius: 1.06, layer: 4, tiltX: 0.32, tiltZ: -0.18, segments: 96, ticks: 24 },
    { radius: 1.15, layer: 5, tiltX: -0.58, tiltZ: 0.42, segments: 96, ticks: 32 },
    { radius: 1.24, layer: 6, tiltX: 0.85, tiltZ: 0.64, segments: 96, ticks: 16 },
  ];
  gimbalArcs.forEach((cfg) => {
    const cx = Math.cos(cfg.tiltX), sx = Math.sin(cfg.tiltX);
    const cz = Math.cos(cfg.tiltZ), sz = Math.sin(cfg.tiltZ);
    const xform = (x, y, z) => {
      const y1 = y * cx - z * sx;
      const z1 = y * sx + z * cx;
      return [x * cz - y1 * sz, x * sz + y1 * cz, z1];
    };
    // Double concentric precision track with architectural gaps
    for (const rOffset of [-0.014, 0.014]) {
      const r = cfg.radius + rOffset;
      for (let s = 0; s < cfg.segments; s++) {
        if (s % 16 === 0 || s % 16 === 1) continue; // Segmented technical HUD arc breaks
        const a0 = (s / cfg.segments) * Math.PI * 2;
        const a1 = ((s + 1) / cfg.segments) * Math.PI * 2;
        const [ax, ay, az] = xform(Math.cos(a0) * r, 0, Math.sin(a0) * r);
        const [bx, by, bz] = xform(Math.cos(a1) * r, 0, Math.sin(a1) * r);
        line(ax, ay, az, bx, by, bz, cfg.layer, (s * 0.031) % 1);
      }
    }
    // Radial compass/caliper ticks between tracks
    for (let t = 0; t < cfg.ticks; t++) {
      const a = (t / cfg.ticks) * Math.PI * 2;
      const innerR = cfg.radius - (t % 2 === 0 ? 0.032 : 0.018);
      const outerR = cfg.radius + (t % 2 === 0 ? 0.032 : 0.018);
      const [ax, ay, az] = xform(Math.cos(a) * innerR, 0, Math.sin(a) * innerR);
      const [bx, by, bz] = xform(Math.cos(a) * outerR, 0, Math.sin(a) * outerR);
      line(ax, ay, az, bx, by, bz, cfg.layer, (t * 0.07) % 1);
    }
  });

  return { data: new Float32Array(vertices), count: vertices.length / FLOATS_PER_VERTEX };
}

export class ProjectionRenderer {
  constructor(canvas, onStats = () => {}) {
    this.canvas = canvas;
    this.onStats = onStats;
    this.gl = null;
    this.program = null;
    this.running = false;
    this.frame = 0;
    this.lastTime = 0;
    this.elapsed = 0;
    this.phase = 0;       // Smoothly integrated rotation phase (prevents speed-change jumps)
    this.swirlPhase = 0;  // Smoothly integrated vortex swirl phase
    this.envelope = 0;
    this.speechPulse = 0; // Fast syllable transient envelope for lifelike speaking pulse
    this.currentMode = 0;
    this.targetMode = 0;
    this.projectionMix = 0;
    this.targetProjectionMix = 0;
    this.modernMix = 0;
    this.targetModernMix = 0;
    this.modernSource = 0;
    this.styleTransition = 1;
    this.projectionSource = 0;
    this.projectionTransition = 1;
    this.wakeAt = -10;
    this.signalFromStore = null;
    this.pointerX = 0;
    this.pointerY = 0;
    this.smoothPointerX = 0;
    this.smoothPointerY = 0;
    this.settings = null;
    this.dprScale = 1;
    this.autoScale = matchMedia('(max-width: 700px)').matches ? 0.84 : 1;
    this.avgFrame = 16.7;
    this.highLoadCount = 0;
    this.lowLoadCount = 0;
    this.fps = 60;
    this.fpsFrames = 0;
    this.fpsStart = performance.now();
    this.statsSentAt = 0;
    this.reducedMotion = matchMedia('(prefers-reduced-motion: reduce)').matches;
    this.onReducedMotionChange = (event) => { this.reducedMotion = event.matches; };
    this.motionQuery = matchMedia('(prefers-reduced-motion: reduce)');
    this.motionQuery.addEventListener?.('change', this.onReducedMotionChange);
    this.onVisibility = () => { if (document.hidden) this.stop(); else this.start(); };
    this.resizeObserver = new ResizeObserver(() => this.resize());
    this.resizeObserver.observe(canvas);
    document.addEventListener('visibilitychange', this.onVisibility);
    this.points = createPointGeometry();
    this.wires = createWireGeometry();
    this.initialize();
  }

  initialize() {
    try {
      const gl = this.canvas.getContext('webgl', { alpha: true, antialias: false, powerPreference: 'low-power', premultipliedAlpha: true });
      if (!gl) throw new Error('WebGL is unavailable');
      this.gl = gl;
      this.program = makeProgram(gl);
      this.locations = {};
      gl.useProgram(this.program);
      for (const name of ['aPosition','aSeed','aSize','aLayer']) this.locations[name] = gl.getAttribLocation(this.program, name);
      for (const name of ['uTime','uPhase','uSwirlPhase','uSignal','uSpeechPulse','uMode','uProjection','uOpacity','uWake','uPixelRatio','uAspect','uPointMode','uCorePass','uModern','uLight','uBrightness','uCoreBrightness','uCursorResponse','uPointer']) {
        this.locations[name] = gl.getUniformLocation(this.program, name);
      }
      this.pointBuffer = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, this.pointBuffer);
      gl.bufferData(gl.ARRAY_BUFFER, this.points.data, gl.STATIC_DRAW);
      this.wireBuffer = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, this.wireBuffer);
      gl.bufferData(gl.ARRAY_BUFFER, this.wires.data, gl.STATIC_DRAW);
      this.coreBuffer = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, this.coreBuffer);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
        0, 0, 0, 0.98, 1.0, 3.0,
        0.04, -0.03, 0.05, 0.65, 0.85, 2.0,
        -0.05, 0.04, -0.04, 0.35, 0.75, 1.0,
      ]), gl.STATIC_DRAW);
      gl.clearColor(0,0,0,0);
      gl.clearDepth(1);
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.ONE, gl.ONE);
      gl.enable(gl.DEPTH_TEST);
      gl.depthFunc(gl.LEQUAL);
      gl.lineWidth(1.0);
      this.resize();
      this.start();
    } catch (error) {
      console.warn('WebGL 3D unavailable; using a projected 3D Canvas fallback:', error.message);
      this.gl = null;
      this.ctx2d = this.canvas.getContext('2d');
      this.resize();
      this.start();
    }
  }

  setSettings(settings) {
    const previous = this.settings;
    this.settings = settings;
    if (!previous || previous.motion.quality !== settings.motion.quality) this.resize();
    if (!previous || previous.appearance.uiStyle !== settings.appearance.uiStyle) {
      this.modernSource = this.modernMix;
      this.targetModernMix = settings.appearance.uiStyle === 'modern' ? 1 : 0;
      this.styleTransition = 0;
    }
    if (!previous || previous.appearance.projection !== settings.appearance.projection) {
      this.projectionSource = this.projectionMix;
      this.targetProjectionMix = settings.appearance.projection === 'ultron' ? 1 : 0;
      this.projectionTransition = 0;
    }
  }

  setVoiceState(state, signalLevel) {
    this.targetMode = STATE_INDEX[state] ?? 0;
    if (state === 'WakeConfirmed' && this.lastVoiceState !== state) this.wakeAt = this.elapsed;
    this.lastVoiceState = state;
    this.signalFromStore = signalLevel;
    if (state === 'Speaking' && this.previousVoiceState !== 'Speaking') this.speechStart = this.elapsed;
    this.previousVoiceState = state;
  }

  resize() {
    const rect = this.canvas.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    const mobile = matchMedia('(max-width: 700px)').matches;
    const dpr = Math.min(window.devicePixelRatio || 1, mobile ? 1.5 : 2);
    const quality = this.settings?.motion?.quality || 'auto';
    const qualityScale = quality === 'eco' ? 0.68 : quality === 'medium' ? 0.84 : this.autoScale;
    const ratio = dpr * qualityScale;
    const width = Math.max(2, Math.round(rect.width * ratio));
    const height = Math.max(2, Math.round(rect.height * ratio));
    if (this.canvas.width !== width || this.canvas.height !== height) {
      this.canvas.width = width;
      this.canvas.height = height;
      if (this.gl) this.gl.viewport(0, 0, width, height);
      if (this.ctx2d) this.ctx2d.setTransform(ratio, 0, 0, ratio, 0, 0);
    }
    this.dprScale = ratio;
    this.aspect = height / width;
  }

  start() {
    if (this.running || document.hidden) return;
    this.running = true;
    this.lastTime = performance.now();
    this.frame = requestAnimationFrame(this.draw);
  }
  stop() { this.running = false; cancelAnimationFrame(this.frame); }

  updateAdaptiveQuality(dt) {
    if ((this.settings?.motion?.quality || 'auto') !== 'auto') return;
    this.avgFrame = this.avgFrame * 0.94 + dt * 0.06;
    if (this.avgFrame > 24) { this.highLoadCount++; this.lowLoadCount = 0; }
    else if (this.avgFrame < 18) { this.lowLoadCount++; this.highLoadCount = 0; }
    if (this.highLoadCount > 65 && this.autoScale > 0.68) {
      this.autoScale = Math.max(0.68, this.autoScale - 0.12);
      this.highLoadCount = 0;
      this.resize();
    } else if (this.lowLoadCount > 360 && this.autoScale < 1) {
      this.autoScale = Math.min(1, this.autoScale + 0.08);
      this.lowLoadCount = 0;
      this.resize();
    }
    const now = performance.now();
    this.fpsFrames++;
    if (now - this.fpsStart > 1000) {
      this.fps = Math.round(this.fpsFrames * 1000 / (now - this.fpsStart));
      this.fpsFrames = 0;
      this.fpsStart = now;
    }
  }

  speakingEnvelope(time) {
    const t = Math.max(0, time - (this.speechStart || 0));
    const phrase = t % 4.5;
    if (phrase > 3.92) return 0.04;
    const syllables = [0.08,0.27,0.48,0.69,0.95,1.18,1.42,1.66,1.94,2.18,2.44,2.68,2.96,3.22,3.48,3.70];
    let value = 0.04;
    for (let i = 0; i < syllables.length; i++) {
      const delta = phrase - syllables[i];
      if (delta >= 0 && delta < 0.28) {
        const accent = i % 4 === 0 ? 0.96 : i % 3 === 0 ? 0.74 : 0.54;
        value = Math.max(value, accent * (1 - Math.exp(-delta*48)) * Math.exp(-delta*8.5));
      }
    }
    // Natural multi-band vocal formant modulation so the sphere syllabically pulses like real speech
    const formant = 0.82 + 0.18 * Math.sin(t * 19.5) + 0.12 * Math.cos(t * 31.0);
    return Math.min(1.0, value * formant);
  }

  draw = (now) => {
    if (!this.running) return;
    const dt = Math.min(50, Math.max(1, now - this.lastTime));
    const dtSec = dt * 0.001;
    this.lastTime = now;
    this.updateAdaptiveQuality(dt);

    const animation = this.settings?.motion?.animations || 'full';
    const motion = animation === 'off' || this.reducedMotion ? 0.045 : animation === 'calm' ? 0.44 : 1;
    this.elapsed += dtSec * motion;

    const state = this.lastVoiceState || 'Standby';
    let rawSignal = this.signalFromStore;
    if (rawSignal == null) {
      rawSignal = state === 'Speaking'
        ? this.speakingEnvelope(this.elapsed)
        : state === 'CapturingQuery'
          ? 0.22 + 0.10 * Math.sin(this.elapsed * 7.2) + 0.06 * Math.cos(this.elapsed * 13.5)
          : state === 'Thinking'
            ? 0.10 + 0.04 * Math.sin(this.elapsed * 4.0)
            : 0.018;
    } else if (state === 'Speaking' && rawSignal > 0.05) {
      // Enrich static or slow external signal with syllabic cadence modulation so speaking always feels alive
      const cadence = 0.72 + 0.28 * Math.sin(this.elapsed * 14.0) * Math.cos(this.elapsed * 8.3) + 0.14 * Math.sin(this.elapsed * 27.0);
      rawSignal = Math.min(1.0, rawSignal * cadence);
    }

    // Smooth body envelope + fast syllable transient envelope
    const easing = 1 - Math.exp(-dt / (rawSignal > this.envelope ? 52 : 210));
    this.envelope += (rawSignal - this.envelope) * easing;
    const fastEase = 1 - Math.exp(-dt / (rawSignal > this.speechPulse ? 24 : 95));
    this.speechPulse += (rawSignal - this.speechPulse) * fastEase;

    // Smooth pointer inertia for fluid 3D parallax
    const pointerEase = 1 - Math.exp(-dt / 140);
    this.smoothPointerX += ((this.pointerX || 0) - this.smoothPointerX) * pointerEase;
    this.smoothPointerY += ((this.pointerY || 0) - this.smoothPointerY) * pointerEase;

    // Smooth mode interpolation
    this.currentMode += (this.targetMode - this.currentMode) * (1 - Math.exp(-dt / 560));

    // Monotonically integrate rotation phase (fixes the time * motionRate jump bug on state changes!)
    const m = this.currentMode;
    const sCurve = (edge0, edge1, x) => {
      const t = Math.max(0, Math.min(1, (x - edge0) / (edge1 - edge0)));
      return t * t * (3 - 2 * t);
    };
    const thinking = sCurve(2.35, 3.45, m) * (1 - sCurve(3.55, 4.15, m));
    const listening = sCurve(1.25, 2.0, m) * (1 - sCurve(2.0, 2.65, m));
    const speaking = sCurve(3.45, 4.25, m) * (1 - sCurve(4.55, 5.0, m));
    const errorMode = sCurve(4.65, 5.35, m);

    const wakeAge = this.elapsed - this.wakeAt;
    const wake = wakeAge < 0 ? 0 : (1 - Math.exp(-wakeAge / 0.18)) * Math.exp(-wakeAge / 0.85);

    const motionRate = 0.14 + thinking * 0.22 + speaking * (0.12 + this.envelope * 0.10) + listening * 0.06 + errorMode * 0.05;
    this.phase += dtSec * motion * motionRate;

    const targetSwirl = thinking * 0.15 + speaking * this.envelope * 0.18 + listening * 0.05 + wake * 0.12;
    this.swirlPhase += (targetSwirl - this.swirlPhase) * (1 - Math.exp(-dt / 320));

    if (this.styleTransition < 1) {
      this.styleTransition = Math.min(1, this.styleTransition + dt / 680);
      const styleEase = this.styleTransition * this.styleTransition * (3 - 2*this.styleTransition);
      this.modernMix = this.modernSource + (this.targetModernMix - this.modernSource) * styleEase;
    }
    if (this.projectionTransition < 1) {
      this.projectionTransition = Math.min(1, this.projectionTransition + dt / 680);
      const eased = this.projectionTransition * this.projectionTransition * (3 - 2*this.projectionTransition);
      this.projectionMix = this.projectionSource + (this.targetProjectionMix - this.projectionSource) * eased;
    }

    if (this.gl) this.drawWebGL(wake);
    else this.drawFallback(wake);

    if (this.settings?.developer?.fps && now - this.statsSentAt > 500) {
      this.statsSentAt = now;
      this.onStats({ fps: this.fps, frameMs: this.avgFrame, scale: this.autoScale });
    }
    this.frame = requestAnimationFrame(this.draw);
  };

  bindBuffer(buffer) {
    const gl = this.gl;
    const loc = this.locations;
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.enableVertexAttribArray(loc.aPosition);
    gl.vertexAttribPointer(loc.aPosition, 3, gl.FLOAT, false, STRIDE, 0);
    gl.enableVertexAttribArray(loc.aSeed);
    gl.vertexAttribPointer(loc.aSeed, 1, gl.FLOAT, false, STRIDE, 3*4);
    gl.enableVertexAttribArray(loc.aSize);
    gl.vertexAttribPointer(loc.aSize, 1, gl.FLOAT, false, STRIDE, 4*4);
    gl.enableVertexAttribArray(loc.aLayer);
    gl.vertexAttribPointer(loc.aLayer, 1, gl.FLOAT, false, STRIDE, 5*4);
  }

  setSceneUniforms(projection, opacity, wake, pointMode, corePass = 0) {
    const gl = this.gl;
    const loc = this.locations;
    gl.uniform1f(loc.uTime, this.elapsed);
    gl.uniform1f(loc.uPhase, this.phase);
    gl.uniform1f(loc.uSwirlPhase, this.swirlPhase);
    gl.uniform1f(loc.uSignal, this.envelope);
    gl.uniform1f(loc.uSpeechPulse, this.speechPulse);
    gl.uniform1f(loc.uMode, this.currentMode);
    gl.uniform1f(loc.uProjection, projection);
    gl.uniform1f(loc.uOpacity, opacity);
    gl.uniform1f(loc.uWake, wake);
    gl.uniform1f(loc.uPixelRatio, this.dprScale);
    gl.uniform1f(loc.uAspect, this.aspect || 1);
    gl.uniform1f(loc.uPointMode, pointMode);
    gl.uniform1f(loc.uCorePass, corePass);
    gl.uniform1f(loc.uModern, this.modernMix);
    gl.uniform1f(loc.uLight, this.settings?.appearance?.uiStyle === 'modern' && this.settings?.appearance?.modernTheme === 'light' ? 1 : 0);
    gl.uniform1f(loc.uBrightness, (this.settings?.appearance?.projectionBrightness || 92) / 92);
    gl.uniform1f(loc.uCoreBrightness, (this.settings?.appearance?.coreBrightness || 88) / 88);
    gl.uniform1f(loc.uCursorResponse, this.settings?.motion?.cursorResponse ? 1 : 0);
    gl.uniform2f(loc.uPointer, this.smoothPointerX || 0, this.smoothPointerY || 0);
  }

  drawScene(projection, opacity, wake, qualityCount) {
    const gl = this.gl;
    const loc = this.locations;
    if (opacity < 0.002) return;
    gl.clear(gl.DEPTH_BUFFER_BIT);
    gl.enable(gl.DEPTH_TEST);
    gl.depthMask(false);
    this.setSceneUniforms(projection, opacity, wake, 0);
    this.bindBuffer(this.wireBuffer);
    gl.drawArrays(gl.LINES, 0, this.activeLineCount || this.wires.count);
    gl.depthMask(true);
    this.setSceneUniforms(projection, opacity, wake, 1);
    this.bindBuffer(this.pointBuffer);
    gl.drawArrays(gl.POINTS, 0, Math.min(qualityCount, this.points.count));
    gl.disable(gl.DEPTH_TEST);
    this.setSceneUniforms(projection, opacity, wake, 1, 1);
    this.bindBuffer(this.coreBuffer);
    gl.drawArrays(gl.POINTS, 0, 3);
    gl.uniform1f(loc.uCorePass, 0);
  }

  drawWebGL(wake) {
    const gl = this.gl;
    gl.useProgram(this.program);
    gl.viewport(0, 0, this.canvas.width, this.canvas.height);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.ONE, gl.ONE);
    const quality = this.settings?.motion?.quality || 'auto';
    const count = quality === 'auto' ? Math.max(2000, Math.floor(QUALITY.auto * this.autoScale)) : (QUALITY[quality] || QUALITY.auto);
    const lineQuality = quality === 'ultra' ? 1 : quality === 'high' ? 0.88 : quality === 'medium' ? 0.68 : quality === 'eco' ? 0.46 : Math.max(0.5, this.autoScale);
    this.activeLineCount = Math.floor(this.wires.count * lineQuality / 2) * 2;
    const projection = this.projectionMix;
    this.drawScene(0, 1-projection, wake, count);
    this.drawScene(1, projection, wake, count);
  }

  drawFallback(wake) {
    const ctx = this.ctx2d;
    if (!ctx) return;
    const rect = this.canvas.getBoundingClientRect();
    ctx.clearRect(0,0,rect.width,rect.height);
    const cx = rect.width*0.5 + this.smoothPointerX*8;
    const cy = rect.height*0.5 + this.smoothPointerY*8;
    const radius = Math.min(rect.width,rect.height)*0.34 * (1 + this.envelope*0.07 + wake*0.05);
    const projection = this.projectionMix > 0.5;
    const color = projection ? '90,225,255' : '255,177,91';
    const rotation = this.phase * 1.8;
    const points = Math.min(this.points.count, 900);
    ctx.save();
    const glow = ctx.createRadialGradient(cx,cy,0,cx,cy,radius*1.32);
    glow.addColorStop(0,`rgba(${color},${0.20 + this.envelope*0.24})`);
    glow.addColorStop(0.55,`rgba(${color},0.06)`);
    glow.addColorStop(1,`rgba(${color},0)`);
    ctx.fillStyle=glow;ctx.beginPath();ctx.arc(cx,cy,radius*1.32,0,Math.PI*2);ctx.fill();
    for(let i=0;i<points;i++) {
      const index=i*FLOATS_PER_VERTEX;
      const layer=this.points.data[index+5];
      if (projection && layer >= 3.8) continue;
      const x=this.points.data[index],y=this.points.data[index+1],z=this.points.data[index+2];
      const dir = (layer === 1 || layer === 5) ? -0.8 : 1;
      const rot = rotation * dir * (0.7 + Math.min(layer, 3)*0.18);
      const rx=x*Math.cos(rot)-z*Math.sin(rot);
      const rz=x*Math.sin(rot)+z*Math.cos(rot);
      const depth=3.72-rz;
      const perspective=2.42/depth;
      const px=cx+rx*perspective*radius*1.15;
      const py=cy-y*perspective*radius*1.15;
      const size=Math.max(0.6,this.points.data[index+4]*Math.min(1.5,3.72/depth)*0.48);
      const alpha=(0.18+Math.max(0,rz)*0.46)*this.points.data[index+3];
      ctx.fillStyle=`rgba(${color},${alpha})`;
      ctx.beginPath();ctx.arc(px,py,size,0,Math.PI*2);ctx.fill();
    }
    ctx.restore();
  }

  destroy() {
    this.stop();
    document.removeEventListener('visibilitychange', this.onVisibility);
    this.motionQuery.removeEventListener?.('change', this.onReducedMotionChange);
    this.resizeObserver.disconnect();
    if (this.gl) {
      this.gl.deleteBuffer(this.pointBuffer);
      this.gl.deleteBuffer(this.wireBuffer);
      this.gl.deleteBuffer(this.coreBuffer);
      this.gl.deleteProgram(this.program);
      this.gl.getExtension('WEBGL_lose_context')?.loseContext();
    }
  }
}