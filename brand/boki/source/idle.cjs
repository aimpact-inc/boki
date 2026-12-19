// Rest pose, one four-second cycle. The paws stay planted while the chest lifts.
module.exports = function idle(t, head) {
  const phase = (t % 1 + 1) % 1, tau = Math.PI * 2;
  const pulse = (center, halfWidth) => {
    const u = Math.min(1, Math.abs(phase - center) / halfWidth);
    return .5 + .5 * Math.cos(Math.PI * u);
  };
  const breath = Math.sin(tau * 2 * phase - 1.1);
  const rise = breath * 4;
  const blink = pulse(.325, .035);
  const attentive = pulse(.68, .195);
  const flick = (delay) => 13 * pulse(.605 + delay,.067) - 6 * pulse(.68 + delay,.056)
    + 10 * pulse(.749 + delay,.07) - 2 * pulse(.82 + delay,.061);
  const tip = flick(.021), root = flick(0);
  const paw = (d,fill='#FFF5E6') => '<path d="'+d+'" fill="'+fill+'"/>';
  const line = (d) => '<path d="'+d+'" fill="none" stroke-width="8"/>';
  const tail = '<g id="idle-tail">' + paw(
    `M443 390 Q${467+root} 386 ${477+tip} 362
     C${495+tip} 322 ${541+root} 397 485 429 Z`
  ) + '</g>';
  const torso = '<g id="idle-chest">' + paw(
    `M206 449 C209 ${408-rise} 244 ${361-rise} 302 ${341-rise}
     C339 ${334-rise} 350 ${371-rise} 405 ${367-rise}
     C464 ${361-rise} 497 411 497 451
     C497 492 475 499 440 500 L362 498 Q320 504 268 493 L203 482 Z`, '#FFAA0B'
  ) + '</g>';
  const front = '<g id="idle-paws">' +
    paw('M258 483 C251 504 231 503 202 503 C166 503 147 497 149 471 C151 442 180 419 209 424 C239 426 262 445 258 483Z') +
    line('M176 498 Q172 481 183 467 M208 501 Q203 485 213 472') +
    paw(`M343 ${439-rise*.35} C320 ${422-rise*.4} 260 ${433-rise*.4} 250 472 C240 511 297 509 322 505 C341 501 352 495 378 499`) +
    line('M272 502 Q266 486 278 474 M302 505 Q297 485 307 477') +
    '<path d="M399 451 Q396 420 423 405" fill="none"/>' +
    paw('M436 458 C406 437 373 457 369 483 C366 505 401 504 440 500') +
    line('M399 500 Q393 486 404 476') + '</g>';
  return '<g id="idle" transform="translate(9 28) scale(.93)"><g transform="translate(-64 -64)" fill="none" stroke="#0B1830" stroke-width="11" stroke-linejoin="round" stroke-linecap="round">' + tail + torso + front + '</g>' +
    head({ x:241 + 2*attentive, y:194 - 4.5*breath - 4*attentive + 2*blink,
      w:360, angle:-3 + .5*breath + 3*attentive,
      ear:1 + .8*Math.sin(tau*2*phase-1.6) + 5*attentive, blink,
      lookX:.009*attentive, lookY:-.006*attentive }) + '</g>';
};
