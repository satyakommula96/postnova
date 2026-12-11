#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Fills the demo calendar and address book (a local Stalwart, see
README.md) for the store screenshots: a month of fictional events around
today, and fictional people. Dates are relative to today, so the month
always looks current.

    python3 packaging/screenshots/seed_dav.py [server URL]

The default server is http://127.0.0.1:18081.
"""
import base64
import datetime as dt
import sys
import urllib.request

SERVER = sys.argv[1].rstrip("/") if len(sys.argv) > 1 else "http://127.0.0.1:18081"
URL = f"{SERVER}/dav/cal/alex%40example.com/default/"
BOOK = f"{SERVER}/dav/card/alex%40example.com/default/"
LOGIN = "alex@example.com:demo"

today = dt.date.today()
monday = today - dt.timedelta(days=today.weekday())


def day(offset_weeks, weekday):
    """A day relative to this week's Monday: (0, 0) is this Monday."""
    return monday + dt.timedelta(weeks=offset_weeks, days=weekday)


def stamp(d, hour=None, minute=0):
    if hour is None:
        return f"VALUE=DATE:{d:%Y%m%d}"
    return f"{d:%Y%m%d}T{hour:02d}{minute:02d}00"


# (uid, summary, start, end, extra lines); all-day ends are exclusive.
EVENTS = [
    ("standup", "Stand-up", (day(-2, 0), 9, 30), (day(-2, 0), 9, 45),
     ["RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR"]),
    ("planning", "Sprint planning", (day(-1, 1), 10, 0), (day(-1, 1), 11, 30), []),
    ("pairing", "Pairing: offline sync", (day(0, 1), 14, 0), (day(0, 1), 15, 30),
     ["LOCATION:Room Orion"]),
    ("lunch", "Lunch with Sam", (day(0, 2), 12, 30), (day(0, 2), 13, 30), ["LOCATION:Taco Loco"]),
    ("design", "Design review", (day(0, 3), 10, 0), (day(0, 3), 11, 0), []),
    ("roadmap", "Q1 roadmap review", (day(0, 4), 15, 0), (day(0, 4), 16, 0), []),
    ("offsite", "Team offsite, Lisbon", (day(1, 1),), (day(1, 4),), []),
    ("one-on-one", "1:1 with Priya", (day(1, 0), 11, 0), (day(1, 0), 11, 30), []),
    ("dentist", "Dentist", (day(1, 4), 8, 30), (day(1, 4), 9, 15), []),
    ("release", "Release 2.0", (day(2, 2),), (day(2, 3),), []),
    ("demo", "Customer demo", (day(2, 1), 16, 0), (day(2, 1), 17, 0), []),
    ("holidays", "Holidays", (day(2, 4),), (day(3, 5),), []),
    ("book-club", "Book club", (day(-1, 3), 19, 0), (day(-1, 3), 20, 30), []),
    ("retro", "Retrospective", (day(-1, 4), 14, 0), (day(-1, 4), 15, 0), []),
    ("mountain", "Mountain trip", (day(-2, 5),), (day(-1, 0),), []),
]


def ics(uid, summary, start, end, extra):
    if len(start) == 1:
        span = [f"DTSTART;{stamp(start[0])}", f"DTEND;{stamp(end[0])}"]
    else:
        span = [f"DTSTART:{stamp(*start)}", f"DTEND:{stamp(*end)}"]
    lines = [
        "BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//Postnova//demo//EN",
        "BEGIN:VEVENT", f"UID:{uid}@demo.example.com",
        f"DTSTAMP:{dt.datetime.now(dt.timezone.utc):%Y%m%dT%H%M%SZ}",
        f"SUMMARY:{summary}", *span, *extra,
        "END:VEVENT", "END:VCALENDAR", "",
    ]
    return "\r\n".join(lines).encode()


auth = "Basic " + base64.b64encode(LOGIN.encode()).decode()
# The calendar's name, as the sidebar shows it.
rename = urllib.request.Request(
    URL,
    data=b'<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:"><d:set><d:prop>'
    b"<d:displayname>Work</d:displayname></d:prop></d:set></d:propertyupdate>",
    method="PROPPATCH",
    headers={"Authorization": auth, "Content-Type": "application/xml"},
)
urllib.request.urlopen(rename).close()
for event in EVENTS:
    request = urllib.request.Request(
        f"{URL}{event[0]}.ics",
        data=ics(*event),
        method="PUT",
        headers={"Authorization": auth, "Content-Type": "text/calendar; charset=utf-8"},
    )
    urllib.request.urlopen(request).close()

# (uid, given, family, email, organisation, title, phone)
PEOPLE = [
    ("priya", "Priya", "Raman", "priya@lumenworks.example", "Lumenworks", "Product lead", "+1 555 0101"),
    ("marco", "Marco", "Bellini", "marco@lumenworks.example", "Lumenworks", "Engineer", "+1 555 0102"),
    ("lena", "Lena", "Okafor", "lena@lumenworks.example", "Lumenworks", "Designer", "+1 555 0103"),
    ("sam", "Sam", "Lee", "sam.lee@mailbox.example", "", "", "+1 555 0104"),
    ("jonas", "Jonas", "Weber", "jonas.weber@mailbox.example", "", "", ""),
    ("aiko", "Aiko", "Tanaka", "aiko@northwind.example", "Northwind Hosting", "Account manager", "+81 555 0105"),
    ("diego", "Diego", "Alvarez", "diego@orbitdigest.example", "The Orbit Digest", "Editor", ""),
    ("emma", "Emma", "Schultz", "emma.schultz@lumenworks.example", "Lumenworks", "Engineering manager", "+49 555 0106"),
    ("farah", "Farah", "Haddad", "farah@studio-kite.example", "Studio Kite", "Illustrator", ""),
    ("noah", "Noah", "Kim", "noah.kim@mailbox.example", "", "", "+1 555 0107"),
    ("olivia", "Olivia", "Brown", "olivia@lumenworks.example", "Lumenworks", "Support", ""),
    ("ravi", "Ravi", "Menon", "ravi.menon@mailbox.example", "", "", "+91 555 0108"),
]


def vcard(uid, given, family, email, org, title, phone):
    lines = [
        "BEGIN:VCARD", "VERSION:3.0", f"UID:{uid}@demo.example.com",
        f"FN:{given} {family}", f"N:{family};{given};;;", f"EMAIL;TYPE=WORK:{email}",
    ]
    if org:
        lines.append(f"ORG:{org}")
    if title:
        lines.append(f"TITLE:{title}")
    if phone:
        lines.append(f"TEL;TYPE=CELL:{phone}")
    lines += ["END:VCARD", ""]
    return "\r\n".join(lines).encode()


for person in PEOPLE:
    request = urllib.request.Request(
        f"{BOOK}{person[0]}.vcf",
        data=vcard(*person),
        method="PUT",
        headers={"Authorization": auth, "Content-Type": "text/vcard; charset=utf-8"},
    )
    urllib.request.urlopen(request).close()
print(f"seeded {len(EVENTS)} events around {today} and {len(PEOPLE)} contacts")
