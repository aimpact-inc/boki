const { pi, place, path, oval, line, pair, face } = require('./puppy.cjs')
const { sin, cos, abs, max } = Math

// Paws stay planted while the haunch shifts. The white socks begin below the hock.
function standing(i, a) {
  const shift = 17 * sin(2 * a),
    up = 4 * sin(4 * a)
  const rump = place(
    shift,
    up,
    0,
    1,
    path(
      'M345 480 Q435 468 504 467 C634 444 745 528 709 663 Q702 684 700 719 L605 733 Q573 690 497 704 L347 699Z',
      'ear',
    ) +
      path(
        'M571 539 C661 505 726 573 705 627 L697 612 Q703 641 690 662 L689 651 Q668 702 611 729 L552 696Z',
        'chest',
      ),
  )
  const farHind =
    path(`M${582 + shift} 669 Q${603 + shift} 697 614 734 L703 726 L${699 + shift} 641Z`, 'leg') +
    path('M608 716 Q651 694 702 709 Q715 779 688 788 Q667 796 618 791 C587 788 591 752 615 746Z', 'white') +
    line('M636 762 Q626 774 634 788', '#efc197', 5)
  const belly =
    path(
      `M202 492 Q291 386 413 452 Q440 485 ${518 + shift} 465 L${544 + shift} 695 Q424 753 275 702Z`,
      'fur',
    ) + path('M261 615 Q327 674 382 682 L369 671 Q426 688 483 665 L501 720 Q401 736 287 702Z', 'chest')
  const farFront =
    path('M290 667 L316 735 C285 742 297 774 324 774 H374 Q400 774 404 679Z', 'chest') +
    line('M325 747 Q316 756 322 771', '#cf9264', 5)
  const nearFront =
    path('M293 471 Q152 513 200 678 Q243 723 302 685 L334 529Z', 'fur') +
    path('M197 669 Q242 698 301 685 Q305 710 283 763 Q277 792 206 784 C153 784 172 734 215 728Z', 'white') +
    pair((k) => line(`M${216 + 15 * k} 750 q-12 13 -6 30`, '#efc197', 5))
  const thigh =
    path(
      `M${474 + shift} ${474 + up} C${378 + shift} 523 ${397 + shift} 658 ${450 + shift} 705 Q${510 + shift} 717 555 749 L${580 + shift} 669 L${649 + shift} 510 Q${600 + shift} 445 ${474 + shift} ${474 + up}`,
      'fur',
    ) +
    path(
      `M${449 + shift} 700 Q${510 + shift} 717 555 747 Q546 800 519 805 Q436 821 433 791 Q430 763 467 753Z`,
      'white',
    ) +
    pair((k) => line(`M${478 + 14 * k} 775 q-12 11 -7 31`, '#edbb8c', 5))
  const marking = place(
    shift,
    up,
    0,
    1,
    path(
      'M586 514 Q642 535 644 579 C648 633 626 693 558 722 L551 673 L544 691 Q522 656 552 592 L556 608 Q575 581 575 565 L584 579 L586 544 L598 552Z',
      'white',
    ),
  )
  const tail = place(
    607 + shift,
    519 + up,
    24 * sin(4 * a - 0.45),
    1,
    path('M-28 -11 Q-19 -56 38 -84 C100 -63 91 57 13 19Z', 'fur') +
      path('M38 -84 C100 -63 91 57 9 17 Q32 -42 38 -84', 'white'),
  )
  const ruff = path('M178 430 Q116 481 157 557 L178 528 Q143 582 184 621 Q199 528 336 502 L405 448Z', 'white')
  const eye = Math.max(0, 1 - abs(i - 24) / 3)
  const head = place(
    258 + 5 * sin(2 * a),
    347 + 4 * sin(2 * a),
    18 + 3.5 * sin(2 * a - 0.7),
    1.13,
    face({ blink: eye, ears: [-5 + 3 * sin(4 * a), 3], pant: 4 * sin(2 * a) }),
  )
  return place(
    27,
    4,
    0,
    0.593,
    farFront + farHind + rump + belly + nearFront + thigh + marking + tail + ruff + head,
  )
}
function profile(a) {
  const backEar = place(
    591,
    261,
    4 * sin(2 * a + 0.4),
    1,
    path('M-122 -74 C-71 -267 42 -172 53 7 L-30 68Z', 'ear') +
      path('M-77 -93 Q-16 -233 34 3 L-20 20Z', 'inner'),
  )
  const nearEar = place(
    462,
    349,
    7 * sin(2 * a - 0.8),
    1,
    path('M-15 86 C-156 35 -187 -244 -50 -209 Q102 -185 128 -36Z', 'ear') +
      path('M-5 59 C-105 33 -145 -193 -45 -172 Q68 -145 94 -21Z', 'inner'),
  )
  const skull =
    path(
      'M406 438 Q428 421 432 398 Q437 418 475 401 C512 167 676 222 724 327 Q733 350 773 339 L716 476 L532 505 Q460 503 439 472 L451 472 Q413 466 406 438',
      'fur',
    ) + path('M615 239 Q686 231 724 326 Q732 342 771 339 L763 366 Q720 377 683 390 Q715 295 615 239', 'white')
  const smile =
    path(
      'M505 469 Q506 426 563 402 L537 424 Q580 374 659 389 Q682 394 694 365 Q702 339 774 341 C816 450 719 514 629 538 Q562 544 533 490 L530 505 Q507 489 520 461Z',
      'white',
    ) +
    path('M669 413 Q726 461 780 403 Q743 432 752 460 C767 520 689 493 669 413', 'mouth') +
    path('M687 438 Q720 427 741 459 C763 504 708 506 687 438', 'tongue') +
    path('M744 365 C746 346 794 329 792 369 Q789 401 770 392 Q743 381 744 365', 'nose')
  return (
    backEar +
    nearEar +
    skull +
    smile +
    oval(663, 359, 23, 29, 'eye') +
    oval(670, 347, 7, 7, '#ffffff') +
    place(630, 300, -34, 1, oval(0, 0, 27, 15, 'white'))
  )
}
// Each diagonal pair shares a contact phase. Affine bone placement keeps the paw level on contact.
function leg(x, y, phase, front, near) {
  const forward = sin(phase),
    lift = max(0, cos(phase))
  const px = x + forward * 91 + (front ? 22 : -21)
  const py = 742 - lift * 54
  const bend = front ? -1 : 1
  const kneeX = x + bend * 39 + forward * 35
  const kneeY = y + 59 - 15 * lift
  const pitch = cos(phase) > 0 ? (front ? -20 : 34) * lift - 15 * forward : 0
  const coat = near ? 'fur' : 'leg',
    sock = near ? 'white' : 'chest'
  const legPath = `M${x - 70} ${y - 25} Q${kneeX - 68} ${kneeY + 10} ${px - 46} ${py + 5} L${px + 41} ${py + 2} Q${kneeX + 66} ${kneeY - 9} ${x + 59} ${y - 40} Q${x + 4} ${y - 126} ${x - 70} ${y - 25}Z`
  const foot = place(
    px,
    py,
    pitch,
    1,
    path(
      'M-52 -26 Q-49 -50 1 -48 Q40 -48 43 -36 Q51 -21 68 -9 C96 12 73 39 47 40 L-7 40 Q-55 41 -52 -26',
      sock,
    ) + line('M42 10 Q54 19 49 37', near ? '#efbf96' : '#e2a06c', 5),
  )
  return path(legPath, coat) + oval(px, py - 17, 47, 29, sock) + foot
}
function running(a) {
  const bounce = 15 * cos(2 * a)
  const backY = 591 + bounce,
    chestY = 582 + bounce
  const legs = (near) =>
    leg(206, backY, a + (near ? pi : 0), false, near) + leg(506, chestY, a + (near ? 0 : pi), true, near)
  const back = place(
    0,
    bounce,
    0,
    1,
    place(
      140,
      492,
      8 * sin(2 * a),
      1,
      path('M-58 40 Q-111 -20 -42 -85 Q12 -69 47 -7Z', 'fur') +
        path('M-58 40 Q-111 -20 -42 -85 Q-44 -22 11 2Z', 'white'),
    ) +
      path(
        'M53 646 C27 515 155 432 280 468 Q399 502 491 431 Q689 421 614 646 Q583 750 246 682 Q75 742 53 646',
        'fur',
      ) +
      path(
        'M144 657 Q259 639 361 677 L338 664 Q373 680 418 654 L409 671 L437 655 Q442 679 519 642 L533 690 Q351 740 144 657',
        'chest',
      ),
  )
  const nearHaunch = place(
    0,
    bounce,
    0,
    1,
    path('M53 640 C34 507 157 444 257 472 Q305 630 232 666 Q151 717 91 691Z', 'fur') +
      path(
        'M53 644 Q33 551 124 527 L111 554 L128 542 L119 578 L135 565 Q114 601 136 591 Q144 663 70 671Z',
        'white',
      ),
  )
  const neck = place(
    0,
    bounce,
    0,
    1,
    path(
      'M399 463 L558 409 Q676 433 611 631 Q589 592 558 582 L567 606 L516 556 Q480 568 474 531 Q424 531 445 506 Q413 504 399 463',
      'white',
    ),
  )
  const head = place(555, 418 + bounce * 0.65, 3 * sin(2 * a), 1, place(-555, -418, 0, 1, profile(a)))
  return place(30, 22, 0, 0.556, legs(false) + back + legs(true) + nearHaunch + neck + head)
}
module.exports = { standing, running }
