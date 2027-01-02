# Create a rewarded action

An action asks someone to do a thing in the real world and prove it. This guide
takes you from an idea to a live action that pays people, and then shows you
how to see whether anyone takes it up.

- [Before you start](#before-you-start)
- [1. Choose what to ask for](#1-choose-what-to-ask-for)
- [2. Write the action](#2-write-the-action)
- [3. Choose proof that can be checked](#3-choose-proof-that-can-be-checked)
- [4. Set the place and the radius](#4-set-the-place-and-the-radius)
- [5. Set the dates and the limit](#5-set-the-dates-and-the-limit)
- [6. Set the reward](#6-set-the-reward)
- [7. Save, fund, and publish](#7-save-fund-and-publish)
- [8. Share it and see who takes it up](#8-share-it-and-see-who-takes-it-up)
- [9. Handle reviews and appeals](#9-handle-reviews-and-appeals)
- [10. Pause it, end it, and what happens to the money](#10-pause-it-end-it-and-what-happens-to-the-money)
- [Do it through the API](#do-it-through-the-api)
- [Do it with an agent](#do-it-with-an-agent)

## Before you start

Sign in to Verily with your email. You can write, save, and publish an action
in the phone app or in a browser.

To pay a reward you also need:

- A Solana wallet, in one of two places: in your browser, or as an app on an
  Android phone that has Verily too. On an iPhone, use the browser inside a wallet
  app, because Verily's own app can't open a wallet there yet.
- The same wallet on an Android phone that has Verily, later on. Only the wallet
  that funds a reward can end it early or take back what's left, and neither works
  in a browser yet. So if you fund in a browser, use a wallet that you can also open
  in a wallet app on such a phone.
- The whole reward in USDC in that wallet, plus a little SOL for network fees
  and a small deposit. You get the deposit back when you close the reward.

**Rewards are still being tested** on Solana devnet, a test network whose USDC
and SOL have no value. Nobody has yet funded a reward, been paid, or taken money
back with a real wallet. Rewards are also off on a Verily server until the
people who run it turn them on. The form's **Reward** section says which of the
two you have, before you enter an amount.

## 1. Choose what to ask for

Pick one thing that a stranger can do without asking you a question, and that a
phone can record while they do it.

A good action passes three tests:

- **It happens at a moment.** "Climb the hill" works. "Get fitter" doesn't.
- **Someone who wasn't there can check it.** If you can't say what the proof
  must show in one sentence, make the action smaller.
- **It's safe and legal for anyone who tries it.** You won't be there to stop
  them.

Verily checks the proof for you. You only see it when someone appeals a
rejection. Use an action to get something done, not to collect photos or
recordings.

The rest of this guide uses one example. A made-up walking club wants people to
climb Arthur's Seat, a hill in Edinburgh, before the end of January. If you try it
yourself after its dates have passed, choose later ones.

## 2. Write the action

Open **Create** and select **Post an action**. You can start from a template,
or fill in **The action** yourself:

- **Title** is what people see in the list. Say what they do. It can be up to
  128 characters.
- **What people do** is the full request. Include what to bring, what to avoid,
  and anything that would make the proof fail. It's optional, and can be up to
  4,000 characters.

If **Describe the action** drafts one for you, check every field before you
save. When you've already written something, the app asks before a template or a
draft replaces it.

In the example:

| Field          | Value                                                                                                         |
| -------------- | ------------------------------------------------------------------------------------------------------------- |
| Title          | Climb Arthur's Seat                                                                                           |
| What people do | Walk to the top of Arthur's Seat and photograph the city from the summit. Go in daylight and wear good shoes. |

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/editor-action-and-place.png" alt="The form's first two sections. Under The action: the title Climb Arthur's Seat and its description. Under A place: the name Arthur's Seat, Edinburgh, the buttons Use my location and Coordinates with both coordinates filled in, a map with the pin in the middle of a hatched circle, arrows that move the pin, and the radius, within 150 m of the pin, with buttons that make it smaller and larger." width="390">

## 3. Choose proof that can be checked

Under **Proof**, choose between one and five kinds. People capture phone proof
live in the Verily phone app. They can't upload a file or use a browser. The
action's page opens in a browser too, but in place of **Start** it leads to the
app: with a button on a phone, and with a code to scan on a computer.

| Choice           | What it proves                                                           | Use it when                                                           |
| ---------------- | ------------------------------------------------------------------------ | --------------------------------------------------------------------- |
| **Photo**        | A picture taken at that moment shows what you asked for                  | One picture settles it                                                |
| **Video**        | A recording made at that moment shows it happening                       | It takes time to do, or you want the camera to count reps             |
| **Audio**        | A recording made at that moment has the sound you asked for              | You can hear it but not see it                                        |
| **Be there**     | The phone reported a fresh location inside your radius                   | Being at the place matters and people will be outdoors                |
| **Phone motion** | The phone turned, shook, or stayed still the way you asked               | The movement is the point. It says nothing about where they were      |
| **Venue code**   | They scanned a code that you showed them in the last few minutes         | It's indoors or at an event, and someone can hold up a screen         |
| **App confirms** | Your own software said it happened. Verily doesn't check the act itself. | Only your system knows, such as an order or a class that was attended |

**App confirms** can't be combined with the others, because then your App
vouches for the action instead of Verily. See
[Do it through the API](#do-it-through-the-api).

Each kind you choose opens its own fields further down, under a heading such as
**Take a photo** or **Be at a place**:

- **What to call it** and **What people do for it** are shown to participants.
- **What Verily should check** is for photo, video, and audio. It's the test
  the proof has to pass, in 10 to 2,000 characters. Participants don't see it,
  so put everything they need in **What people do for it**. A hidden rule only
  gets honest people rejected.
- **Quick check (optional)** has everyone show a hand gesture or a thing, or
  record a sound, that Verily recognises by itself. Nothing is checked until you
  pick which one. People read it before they start, such as a thumbs-up, so don't
  pick the answer to a riddle. Verily checks this on its server after the proof
  is sent, and nothing guides people while they capture. So say in **What people
  do for it** how to show it, for example close to the camera. With a quick
  check, **What Verily should check** is optional.
- **Shortest (seconds)** and **Longest (seconds)** set the length of a
  recording, from 3 to 300. The app stops a recording just before the longest
  length. It doesn't send one that's too short, so people have to make it again.
- **Ask for a spoken word** gives each person a new word to say while they
  record. That makes an old or generated clip hard to pass off as new. It's on
  until you turn it off. People read before they start that there's a word to
  say, and how long to record if you changed the lengths.

Two kinds together are often stronger than one. A location shows that someone
was there, and a photo shows what they did. But every kind you add is one more
thing that can fail, so ask for the fewest that settle it.

In the example, tick **Photo** and **Be there**. Under **Take a photo**:

| Field                    | Value                                                                |
| ------------------------ | -------------------------------------------------------------------- |
| What to call it          | Photograph the view                                                  |
| What people do for it    | Take one photo from the summit that shows the city below.            |
| What Verily should check | The photo is taken outdoors from high ground and shows a city below. |

And under **Be at a place**:

| Field                 | Value                                       |
| --------------------- | ------------------------------------------- |
| What to call it       | Check in at the top                         |
| What people do for it | Share your location when you reach the top. |

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/editor-proof.png" alt="The Proof section with Photo and Be there ticked. Below, Take a photo has a name, instructions, what Verily should check, and an optional quick check for a hand gesture or a thing with nothing picked. Be at a place has a name and instructions." width="390">

### Showing a venue code

Save the draft and select **Show venue code**. Show that screen at the venue.
Each code works for one person and lasts five minutes, and the screen gets a
new one by itself. A photo of the code is no use later. Once the action is live,
open it from **Create** with **Details** to show the code again.

## 4. Set the place and the radius

Under **A place**, fill in **Where the action happens**. Everyone sees this
name. It's required even if you don't check location.

For a **Be there** check, also set:

- **The pin.** The map starts with the region around the city that your time zone
  is named after, or with the whole world if the app can't tell. Zoom in until
  you see streets, move the map until the pin is on your place, and select
  **Place the pin here**. The pin stays in the middle, so from then on moving the
  map moves the pin. The arrow buttons move it in small steps. You can also
  select **Use my location** while you're standing there. Or select
  **Coordinates** and paste them from another map app, such as
  `55.9441, -3.1618`, into **Latitude**. That fills in **Longitude** too.
- **The radius**, from 10 m to 5,000 m. It's under the map once the pin is
  placed, such as **Within 100 m of the pin**. The minus and plus buttons beside
  it make it smaller and larger. The hatched circle on the map is the area where
  a check-in counts.

Choose 100 m or more unless you've tried a smaller radius on the spot. Phones
can be tens of metres out, and more near tall buildings.

One bad position doesn't cost anyone their attempt. The app says what went
wrong, and they can check in again:

- **They're outside the radius.** They can move closer and try again, but each
  attempt allows five checks from outside. The fifth is final: the attempt is
  rejected, and an appeal can't change that.
- **The position is vague or old, or the phone's clock is wrong.** Verily
  ignores the position, and it doesn't use up one of the five. Vague means that
  the phone itself says it could be more than 100 m out. That's common indoors,
  so use a venue code there.

**People aren't shown exactly where your pin is.** The action's page gives the
name of the place and how close they have to be, such as "Be within 150 m of the
pin". But the map beside it is only a drawing, and the map in **Do** shows a
rough area. So use a name that people can find on their own map. If the place is
large, say in **What people do** which part of it to go to.

In the example:

| Field                    | Value                    |
| ------------------------ | ------------------------ |
| Where the action happens | Arthur's Seat, Edinburgh |
| Latitude                 | 55.9441                  |
| Longitude                | -3.1618                  |
| Radius                   | 150 m                    |

## 5. Set the dates and the limit

Under **When**, choose **Once** or **Every day**. **Once** gives each person
one attempt, ever. **Every day** gives them one attempt a day, and says where
it's midnight when a new day starts. That's your own time zone, or UTC if the app
can't tell where you are. Select **Change** to type another one, such as
`Europe/London`. Once you've saved the action, its day stays the same wherever
you travel.

- **Opens** and **Closes** start with choices to tap, such as **Straight away**
  or **In a week**. **Pick a date** asks for a day and, if it matters, a time. In
  a browser both have a picker. On a phone, type them as `2027-01-31` and
  `18:00`.
- **Dates are in your own time zone**, which the form names under **When**.
  Everyone else sees them in theirs. Without a time, an action opens at midnight
  and closes at 23:59. Under each date, the form says what it understood, such as
  "Sunday 31 January, 23:59, in 30 days". If the app can't tell where you
  are, the form says "Times are in UTC." and puts "UTC" after every time.
- **Most completions (optional)** stops the action after that many approved
  completions.

If you're paying a reward, make these match it. An action doesn't stop when its
reward is over: it stays live and people can still do it for nothing. A reward is
over after its last payout or when its payouts end, whichever comes first. While
the action would go on after either of them, the form says so under **Reward**,
right after **Payouts end**.

**Stop the action then**, the button under it, fills in what's missing: **Most
completions** with the number of payouts, **Closes** with the date and time at
which payouts end, or both. When it sets **Closes**, it also changes **Payouts
end** to **When it closes**, so the two stay the same. A line at the bottom of the
form says what it set.

The form never does this by itself. If you change the number of payouts or a date
after that, look there again.

A completion that earns nothing counts too, for example when someone has already
earned the most that one person can. So the action can stop before every payout
is used, and you can [take back what's left](#take-back-whats-left).

If you choose a closing date yourself, the payouts end when the action closes
too, unless you choose another date for them.

In the example:

| Field                     | Value                                 |
| ------------------------- | ------------------------------------- |
| **Once** or **Every day** | Once                                  |
| Opens                     | Straight away                         |
| Closes                    | Pick a date: 31 January 2027, no time |
| Most completions          | 25                                    |

## 6. Set the reward

Under **Reward**, enter an amount in **Per completion (USDC)**. The other
fields appear, and the form shows the total as **You lock … in escrow**. If there
is no such field, rewards are off on this server.

| Field                                         | What it means                                                        | Limits                                           |
| --------------------------------------------- | -------------------------------------------------------------------- | ------------------------------------------------ |
| **Per completion (USDC)**                     | What one approved completion pays                                    | Up to 1,000,000, 6 decimals                      |
| **Number of payouts**                         | How many completions are paid                                        | 1 to 2,048                                       |
| **Most payouts one person can earn**          | Above 1 only matters for an action people can do every day           | 1 to 365, and no more than the number of payouts |
| **Payouts end**                               | Proof that reaches Verily after this isn't paid                      | From an hour to a year away                      |
| **Days until you can take back unused funds** | Time after the end for checks, appeals, and people who need a wallet | 3 to 30 days                                     |

People need at least an hour to earn the reward once the action opens. If you
chose a date under **Opens**, payouts have to end at least an hour after it. And
the date under **Closes** can't have passed.

If you already said under **When** how many completions there can be, **Number of
payouts** starts with the same number, so there's one for each. You can change
it. If you said more than 2,048, which is the most that one reward can pay, it
starts at 10.

**The total is the amount for one completion times the number of payouts.** You
lock all of it before the action goes live. Participants can then see that the
money exists, and nobody can be paid more than you planned. Your wallet also
pays the network fee and the deposit that opens the escrow, in SOL. Verily pays
the fee for each payout, so participants don't need SOL.

In the example:

| Field                                     | Value          |
| ----------------------------------------- | -------------- |
| Per completion (USDC)                     | 2              |
| Number of payouts                         | 25             |
| **Total to lock**                         | **50 USDC**    |
| Most payouts one person can earn          | 1              |
| Payouts end                               | When it closes |
| Days until you can take back unused funds | 7              |

The amounts only show the arithmetic. They aren't a suggestion of what to pay.

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-02/editor-when-and-reward.png" alt="The When and Reward sections: Once and Straight away are selected, it closes on Sunday 31 January at 23:59, in 29 days, or after 25 completions, 2 USDC for each of 25 payouts gives the line You lock 50 USDC in escrow, and the payouts end when it closes. Below are the notes that rewards use Solana's test network, so this USDC has no value, and that changes have to be saved before the reward is funded." width="390">

## 7. Save, fund, and publish

**If you fund in a browser, use a wallet that you can also use on an Android
phone.** You need the same wallet there to end the reward early or to take back
what's left, because neither works in a browser yet.

Do these in order. Each step needs the one before it.

1. **Select Save draft.** Only you can see a draft. If something is wrong, the
   form says how many things to fix and explains each one beside its field. Once
   it's saved, the draft is in **Create**, and **Post an action** starts another
   one.
2. **Read the whole draft again, then select Preview.** That opens the action's
   page as people will see it once it's live, and saves first if you changed
   anything. For now, only you can see it. The reward is there too, with a note
   that it still needs funding. **Edit** leads back to the form. Once the draft
   is funded, every field is fixed, not only the reward. People are owed what the
   action said when you locked the money, so to change anything after that you
   need a new action.

   <img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/action-page-preview.png" alt="The preview of Climb Arthur's Seat: This is your action says that this is what people will see once it's live and that only you can see it for now, next to the button Edit. Below are the description, closes 31 January, be within 150 m of the pin, the two proofs, and 2 USDC with 25 rewards left and the note that the reward needs funding before the action can go live. Start is off, because you have to publish it first." width="390">

3. **Select Fund reward** and approve the transaction in your wallet. If your
   browser has several wallets, choose one. Verily then reads the escrow on Solana
   itself, which can take a minute or two. When you see **Your reward is in
   escrow**, it's funded.

   <img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-02/fund-reward.png" alt="The end of the Reward section in a browser that has a wallet, once the draft is saved: below the days until you can take back unused funds and the two notes, it says Your wallet will ask you to lock 50 USDC in escrow on Solana's test network, right above the button Fund reward." width="390">

   If your browser has no wallet, a computer shows a code instead. Scan it with an
   Android phone that has Verily and a wallet app. If the phone's browser opens,
   select **Open the Verily app** there. Once it's funded, the page on your computer
   says so too. An Android phone's own browser shows that button right away. On an
   iPhone, open the draft in the browser inside a wallet app.
4. **Select Publish.** Funding doesn't do this for you. If you changed anything,
   this saves it first. Then Verily asks, because everyone will be able to see
   the action and its details can't change after that. Check the title, and check
   that it says "It goes live with its reward." If it says that people will see
   that it's by "Verily member", select **Choose your name in Settings** first.
   Then select **Publish now**, or **Cancel** to keep the draft.

If you change a field after you save, save again before you fund. Only
**Preview** and **Publish** save by themselves. An action without a reward skips
step 3.

If you come back to the draft later, look for **Locked in escrow** on it in
**Create**. That means it's funded, and the line under it reminds you to publish.
If the draft can't go live any more, because it has closed or its App can't
confirm it, the line says so and what to do. The form says "Your reward is in
escrow." too, and **Publish** has taken the place of **Fund reward**.

**Publish before the payouts end.** After that, the question says "Its reward
has ended, so it goes live without one." A published action can't get a new
reward, so to pay people, select **Cancel**, post a new action, and
[take back the money](#take-back-whats-left) from the old one. If the reward
ends while the question is open, Verily doesn't publish and tells you why.

**Fund and publish before the action closes.** Once the date under **Closes** has
passed, nobody could earn the reward. Until you fund it, choose a later date and
save again. After that the date is fixed, so Verily doesn't publish the draft.
If you try, the form says so and shows two buttons. The draft in **Create** has
them too, the first one for as long as money can still be in escrow:

1. **Your reward** opens the card where you
   [end the reward](#end-the-reward-early), if it's still running, and
   [take back the money](#take-back-whats-left).
2. **Make a copy** fills in a new action. Give it a later date and its own reward.

**If the draft changed somewhere else**, the app tells you. That happens when
you edit it on another device, or when your App or an agent changes it. If you
had nothing unsaved, you see the newer version. If you did, the form keeps what
you typed and shows **Load the newer version** in place of **Save draft**,
**Preview**, and **Publish**. Loading replaces what you typed, so copy anything
you want to keep first.

An action with a reward can't go live until its escrow is funded. The money
goes into an escrow program, not to Verily. [Reward escrow](reward-escrow.md)
explains who can move it and when.

This is the example once it's funded:

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/editor-funded.png" alt="The Reward section of the saved draft: 2 USDC for each of 25 payouts, the notes Funding has started, so these terms are fixed, and Your reward is in escrow, and Preview next to Publish, the main button." width="390">

And this is the question after you select **Publish**:

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/publish-question.png" alt="The question Publish Climb Arthur's Seat, which says that it goes live with its reward, that everyone will be able to see it, and that its details can't change after that, with the buttons Cancel and Publish now." width="390">

### If funding doesn't finish

You don't have to wait on the page. After you approve the transaction, Verily
looks for the money for about three minutes. After that it looks again every few
minutes by itself, and each time you open the draft. Looking doesn't need your
wallet.

**Don't approve it a second time to hurry it along.** Look in your wallet to see
what was sent, then do what the form's message needs:

| The form says                                                                             | What to do                                                                                                                  |
| ----------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| "You declined in your wallet. Nothing was sent."                                          | Select **Fund reward** when you're ready. To change the draft first, see below.                                             |
| "Your wallet didn't answer in time. Try again."                                           | Your wallet may still have the request. Select **Fund reward** again with the same wallet. That can't lock the money twice. |
| "We can't see the escrow yet."                                                            | If you approved it, wait a moment, then select **Check the escrow again**. If you didn't, select **Fund reward**.           |
| "Solana has your escrow, and it's almost final."                                          | Wait a moment, then select **Check the escrow again**.                                                                      |
| "We can't tell yet whether it went through."                                              | Select **Check the escrow again** before you approve anything else.                                                         |
| "No money is locked. You can change this draft, or fund it as it is."                     | Do either. What you were asked to approve before can't lock any money now.                                                  |
| "No money is locked, so you can change this draft again."                                 | The reward's end date has passed too. Choose a later one, select **Save draft**, then fund it.                              |
| "This reward's end date has passed."                                                      | Do the same: a later end date, **Save draft**, then **Fund reward**.                                                        |
| "You started funding this reward with another wallet, so nothing was sent from this one." | Use the first wallet. To use this one instead, wait five minutes and try again.                                             |
| "This draft was changed somewhere else, so no money was sent."                            | Read the newer version. If it's right, fund it.                                                                             |
| "There's an escrow, but it doesn't match this reward, so we can't use it."                | Get the money back first, as described below. Then you can change the draft and fund it again.                              |
| "The wallet request didn't finish. Try again."                                            | Select **Fund reward** again with the same wallet.                                                                          |
| "Rewards aren't available on this server yet."                                            | Nobody has turned rewards on for this server. To post the action without one, clear the amount and select **Save draft**.   |

**If you decline, the draft stays fixed for about five minutes.** Until then, a
request that your wallet already has could still lock the money. Keep the page
open, or come back later. Once Verily sees that no money was locked, the form
says so, and you can change everything again.

After those five minutes, an old request in your wallet can't lock anything. The
escrow program refuses it, however late you approve it.

**If the escrow doesn't match,** the money isn't lost, and nobody can earn it. The
draft shows **Get your money back** with what's in the escrow and the date from
which you can take it back. You need the wallet that funded it, on an Android
phone:

1. That date can be months away. To have the money sooner, select **End this
   escrow early**. Verily says how many days after that you can take it back.
   Then select **End the escrow** and approve it in your wallet.
2. From that date, select **Take back** with the amount and approve it. The money
   doesn't come back by itself.

Once the escrow is closed, you can change the draft and fund it again.

## 8. Share it and see who takes it up

### Share it

A live action appears on the **Do** tab, which shows up to 50 of the newest ones.
Actions with a pin also appear under **Nearby** for people within 25 km. Don't
rely on that alone: send the link to people who might want to do it.

To get the link, select **View action** in **Create**, and then **Copy link**
under **This is your action**. A draft has no such button, because nobody else
can open it. People need to sign in before they can see the action, and they
need the phone app to capture proof. In a phone's browser, the sign-in page has a
button that opens the action in the app. To be paid, they link a wallet under
**Me**, in the Android app or in a browser that has a Solana wallet. On an
iPhone, that is usually the browser inside a wallet app.

Look at the page as they will: in **Create**, select **View action**.

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/action-page-creator.png" alt="The action page as its creator sees it: This is your action with its numbers and the Copy link button, the Your reward card, open until 31 January, be within 150 m of the pin, the two proofs, 2 USDC in escrow with 22 rewards left, and the button Open the Verily app." width="390">

Then try it yourself, in the phone app. You can do your own action, unless your
own App confirms it. It's a real completion, so it uses one of your payouts.

### See who takes it up

Open **Create**. Under **Your actions**, each published action has one line that
says how it's going, such as "5 people started, 3 verified completions".

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/create-list.png" alt="The Create page: a card that says 1 appeal is waiting for your answer, with Open appeals, and below it Climb Arthur's Seat, which is live and has its reward locked in escrow, with 5 people started and 3 verified completions." width="390">

For more, select **View action**. Only you see the numbers under
**This is your action**:

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/action-page-uptake.png" alt="The creator's numbers for Climb Arthur's Seat: 5 people started, 1 attempt being checked, 3 verified completions, 1 attempt not accepted, and 3 of 25 rewards taken, with the buttons Details and Copy link." width="390">

| Line                    | What it means                                                                                                       |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------- |
| 5 people started        | Five different people selected **Start**. Someone who comes back every day still counts once.                       |
| 1 attempt being checked | They sent their proof, and Verily hasn't decided yet.                                                               |
| 3 verified completions  | The proof passed. One person can have several if the action is for every day.                                       |
| 1 attempt not accepted  | The proof was rejected. If an appeal succeeds, it counts as verified instead.                                       |
| 3 of 25 rewards taken   | People earned this many payouts. Some may not have been sent yet, for example because someone still needs a wallet. |

Until someone starts, the page says "Nobody else has started this yet." After
that you always see how many started, the verified completions and, with a
reward, the rewards taken, even at zero. The other two lines appear once there's
something to count. Your own attempts aren't counted, but a reward that you
earned yourself is one of the rewards taken. The numbers stay after the reward or
the action ends.

These are counts, never names or proof. You can't see who took part, how many
people looked at the page, or why proof was rejected.

**Use the numbers to decide what to change:**

- **Nobody starts.** Look at the action as a stranger would. Is it clear? Is it
  far from anyone? Is the reward worth the trip? Did you send the link to
  anyone?
- **People start, but few finish.** It may take longer than it sounds, or the
  proof may be hard to capture.
- **Many aren't accepted.** What people read probably doesn't say what the proof
  has to show.

You can't edit a published action. Pause it and post a better one: open it from
**Create** with **Details** and select **Make a copy**. That fills in a new
action with everything the form shows except the dates. A copy that an App
confirms gets a [key of its own](#set-up-your-app). Nothing is saved until you
save it, and it needs a reward of its own.
[End the reward early](#end-the-reward-early) if the first one has money left.

To run an action again once it has ended or is full, select **Make a copy** on
it in **Create**.

## 9. Handle reviews and appeals

You don't review proof. Verily's checks look at it first. Anything they can't
settle goes to Verily's reviewers, and larger rewards wait for one of them too.

**You decide appeals.** Someone whose proof was rejected can appeal once. While
appeals wait for you, **Create** and **Me** say how many near the top. Verily
also emails you about new ones, at most once a day, until you turn that off at
the bottom of the page with the appeals. Open **Create**, then **Open appeals**:

1. Read what they wrote, and what the proof had to show.
2. Select **Review proof** at every rejected photo, video, or recording.
   **Accept** and **Reject** stay off until you've looked at all of them. A look
   counts for up to five minutes. After that, select **Review proof** again.
3. Write **Your answer**. You can't decide without one, and they'll read it.
4. Select **Accept** to count the proof as verified, or **Reject** to keep the
   decision. If they earn a reward when you accept, the appeal says how much.

The appeal then leaves the list, and the top of the list says what you decided.
They read your answer on the action's page and in **Me**. The app doesn't tell
them who wrote it.

Answer quickly. If you accept, their reward is paid only while a payout is left
and the refund date hasn't passed. The proof is deleted 30 days after the
appeal, and then you can only reject. Each appeal says when it was sent, and in
the last two weeks also until when its photo, video, or recording stays.

You can only overturn a judgment about what a photo, video, or recording shows.
You can't overturn a check-in from outside the radius, a failed check of the
phone itself, proof that was used before, or an App's decision. You can't accept
an attempt in which two proofs were rejected either, or one whose photo, video,
or recording is deleted. In these cases **Accept** is turned off, and the app
says "You can't accept this one. You can reject it and explain why, but then
nobody else can accept it either."

For larger rewards only Verily's reviewers can accept. While one of them still
can, the app says "Only Verily's reviewers can accept this one. If it looks
right to you, leave it to them. If you reject it, nobody can accept it any
more." Those don't count as waiting for you, but they stay in the list. Verily
doesn't promise when a reviewer looks at one. The same limits hold
for them: the proof is deleted 30 days after the appeal, and the reward is paid
only while a payout is left and the refund date hasn't passed.

After you accept, one of Verily's reviewers may still look at the proof before
it counts and earns the reward.

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/appeal.png" alt="An appeal on Climb Arthur's Seat that is waiting for you: when it was sent, the participant's words, what the photo had to show, the photo itself with low cloud above the rooftops of a city, a Reload proof button, a filled-in Your answer field, the note that accepting earns them 2 USDC, and the Accept and Reject buttons." width="390">

## 10. Pause it, end it, and what happens to the money

### Pause the action

Select **Pause** on the action in **Create**. Nobody can start it, and people
who are partway through can't send more proof. Proof they've already sent is
still checked and can still be paid. That includes what they've already asked
your App, if it answers within 24 hours. Select **Publish** to open it again.

Pausing doesn't move the reward or change its dates.

### Check the money

In **Create**, select **Your reward** on the action. The **Your reward** card
reads the escrow on Solana and shows:

- what's **in escrow** now
- what's **owed to people who earned it** and hasn't been sent yet
- what's **left for you if nobody else earns it**
- the date from which you can take back what's left

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/reward-card.png" alt="The Your reward card in a browser: the reward is still running, 50 USDC in escrow, 6 USDC owed to people who earned it, 44 USDC left, the date from which it can be taken back, and a note that only the wallet that funded it can do that, on an Android phone." width="390">

The picture shows the card in a browser, where you can't end a reward or take money
back yet. In the Android app, the button **End this reward early** takes the place
of the last note.

The reward ends by itself on the date you set. Proof that reached Verily by then
is still checked and paid until the refund date, which is the end date plus the
days you chose. **A payout that hasn't been sent by the refund date expires.**
That happens to someone who passed but never linked a wallet. You don't have to
remind them. In the last four days before that date, Verily emails them once or
twice, unless they turned these emails off. Somebody who earns the reward less
than a day before that date may get no email, so they have to link a wallet by
themselves.

If your App confirms the action and you chose **Verily asks it**, what counts is
when somebody last selected **I did it**. Your App then has 24 hours to answer,
also after the reward has ended. Until it answers or can't any more, **Me** tells
them that they're waiting for your App. So does the action's page, which for a
daily action starts afresh each day. If you chose **It tells Verily**, the App's
confirmation has to arrive before the reward ends.

In the example, payouts end on 31 January 2027 at 23:59 and the refund date is
7 February 2027 at the same time.

### End the reward early

Do this if you no longer want to pay for new proof. You need the wallet that
funded the reward, on an Android phone.

1. On the **Your reward** card, select **End this reward early**.
2. Read what will happen. New proof won't earn the reward, proof that Verily
   already has can still be paid, and you can take back the rest after the
   number of days you chose.
3. Select **End the reward** and approve it in your wallet.

Somebody who asked your App before that can still be paid too, if it answers
within 24 hours of being asked.

**You can't undo this, even if you then decline in your wallet.** Verily stops
offering the reward first and asks your wallet second. If you decline, the card
shows **Approve in your wallet**. Select it to finish. If you never do, your
refund date stays where it was when you funded the reward.

**Payouts stop sooner than that, whatever you do in your wallet.** Verily sends
none after the number of days you chose, counted from when you selected **End the
reward**. It reminds the people who passed to link a wallet before then.

Ending the reward doesn't stop the action. It stays live, and people can still
do it for nothing. Pause it too if you don't want that.

### Take back what's left

Money that nobody earned stays in the escrow. **It doesn't come back by itself.**
You can take it back from the refund date, or sooner if every payout has been
sent.

Open the **Your reward** card on an Android phone, select **Take back** with the
amount, and approve it in the wallet that funded the reward. You get everything
that's still in the escrow, and the SOL deposit. If every payout was sent, the
button is **Close the escrow** and only the deposit comes back.

The card then checks Solana, which can take a minute or two. If it says that it
can't tell whether it went through, select **Check again** before you approve
anything else. If it says "We can't see it on the network yet. You can try
again.", it's safe to approve it again.

In the example, if 18 people were paid, 36 USDC went to them. From 7 February
2027 you can take back the other 14 USDC.

**Only the wallet that funded the reward can end it or take money back.** Verily
can't do it for you, and there's no deadline. If you lose that wallet, you lose
what's left.

**Don't close your Verily account while money is in escrow.** Verily can't help
you take it back after that.

## Do it through the API

Use the API when your own software knows that someone did the thing. Your
software is a **Verily App**. It creates the action and confirms each person.
Your App vouches for them, not Verily.

This is a different kind of action from the one above. An API action has
exactly one proof, your App's word, and it can't check a place or a photo.
[Verily for other apps](platform.md) is the full reference, with every field,
limit, and error code. Verily's `/api/v1/openapi.json` has the same for a tool,
[as an OpenAPI document](platform.md#verily-apps).

If you want one person to prove one thing with a photo, a recording, or a
location check, and there's no reward, use a
[verification request](platform.md#2-verify-with-verily-deep-links) instead.

### Set up your App

This part is done once, by a person, in Verily.

1. Open **Create**, then **Manage Apps**. Enter an **App name** and select
   **Register App**. The **Webhook address** is optional, and you can add it
   later.
2. **Save the key and the signing secret before you leave the page.** You see
   them only once. Use **Copy key** and **Copy secret**, store both on your
   server, then select **I've saved both**.
3. Select **Add a return address**, enter the address on your server that people
   come back to after they link, and select **Add address**. The page then shows
   the **Link address** that people open to link your App, with a button that
   copies it. Skip this step if people will paste their
   [link code](platform.md#linking-participants) into your App instead.

The app also offers **Post an action** here. Skip it if your server creates the
actions. If you post one with **App confirms** as its proof, open the App
afterwards: **Actions this App confirms** has the key that your server sends as
`action`, and **Send a confirmation** has an example to copy.

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/app-key-copied.png" alt="The card for a new App named Walking Club: its key with the button Copy key and the word Copied beside it, its signing secret with the button Copy secret, and the button I've saved both." width="390">

If you lose the key, open the App and select **New key**, then revoke the old
one. The page says when each key was last used, so you can see when your server
has moved to the new one. If you lose the secret, select **Rotate secret**.

If you add a **Webhook address**, open the App and select **Send a test**. Verily
calls the saved address at once, and the page says what your server answered or
why the call failed.

<img src="https://f002.backblazeb2.com/file/verily-fun-docs/docs/create-a-rewarded-action/2027-01-01/app-page.png" alt="The top of the page for the App named Walking Club: its name and webhook address with the buttons Save changes, Send a test and Rotate secret, its key with when it was made, No use recorded, and the buttons Revoke and New key, and the App ID with the button Copy App ID." width="390">

### Run an action

| Step                             | Who                           | It worked when                                               |
| -------------------------------- | ----------------------------- | ------------------------------------------------------------ |
| 1. Create a draft                | Your server                   | 201, with the action's `id` and `"revision": 1`              |
| 2. Add and fund a reward         | You, in Verily. It's optional | You see **Your reward is in escrow**                         |
| 3. Publish it                    | Your server, or you           | 200, with `"status": "active"`                               |
| 4. Link to your App              | Each participant              | Your server gets a `subject` for them                        |
| 5. Start the action              | Each participant, in Verily   | Nothing tells your server. Step 6 is refused if they haven't |
| 6. Confirm that they did it      | Your server                   | 202, with `"status": "accepted"`                             |
| 7. Pause it when you're finished | Your server, or you           | 200, with `"status": "paused"`                               |
| 8. Take back what's left         | You, in Verily                | The **Your reward** card says that the reward is closed      |

For step 2, open the draft in Verily, fill in **Where the action happens**, set
the reward, save, and fund it as in [step 6](#6-set-the-reward) and
[step 7](#7-save-fund-and-publish). The API can't set or fund a reward.

In this example the walking club's software confirms who came on a guided walk.
Put your own dates in it: `closesAt` has to be in the future, and `occurredAt` is
when the person did it, within the last 24 hours:

```sh
VERILY_URL=https://app.example.com
VERILY_APP_KEY=your-app-key

# 1. Create a draft. Keep the action's "id" and "revision" from the answer.
curl "$VERILY_URL/api/v1/actions" \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --json '{
    "actionKey": "guided-walk-january",
    "title": "Join a guided walk",
    "description": "Come on one of our Saturday walks. The walk leader marks who came.",
    "recurrence": "once",
    "timeZone": "Europe/London",
    "maxVerifiedCompletions": 25,
    "closesAt": "2027-01-31T23:59:00Z",
    "requirements": [
      {
        "requirementKey": "attendance",
        "title": "Come on the walk",
        "instructions": "Link Verily in the club app, then start this action before the walk.",
        "verification": "push"
      }
    ]
  }'

# 2. If you added a reward in Verily, read the action again. Saving the reward
# raised its "revision", and step 3 needs the new one.
ACTION_ID=the-id-from-the-answer
curl "$VERILY_URL/api/v1/actions/$ACTION_ID" \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)"

# If you lost the "id", find the action by its key. It comes back in a list.
# Without the query, the same route lists all of your App's actions, 50 at a time.
curl "$VERILY_URL/api/v1/actions?actionKey=guided-walk-january" \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)"

# 3. Publish it at the revision you last read. A new draft is revision 1.
curl "$VERILY_URL/api/v1/actions/$ACTION_ID/publish" \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --json '{"expectedRevision": 1}'

# 4. The participant opens this address and agrees to link. Copy the link address
# from your App's page. "state" is a random value of letters and digits that you
# add, keep and check when they return.
LINK_ADDRESS='https://app.example.com/link?app=the-id-of-your-app&redirect_uri=https://club.example.com/verily'
STATE=$(openssl rand -hex 16)
echo "$LINK_ADDRESS&state=$STATE"

# They come back to your return address with a code. Swap it for their subject.
curl "$VERILY_URL/api/v1/links/exchange" \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --json '{
    "code": "the-code-from-the-return-address",
    "redirectUri": "https://club.example.com/verily"
  }'

# 6. Confirm one person. "subject" is the answer to the call above.
curl "$VERILY_URL/api/v1/confirmations" \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --json '{
    "eventId": "walk-2027-01-16-member-42",
    "action": "guided-walk-january",
    "subject": "vls_ABCDEFGHIJKLMNOPQRSTUV",
    "occurredAt": "2027-01-16T11:30:00Z"
  }'

# 7. Pause it. Publishing raised the revision, so it's 2 now.
curl "$VERILY_URL/api/v1/actions/$ACTION_ID/pause" \
  --header "Authorization: Bearer $VERILY_APP_KEY" \
  --header "Verily-Timestamp: $(date +%s)" \
  --json '{"expectedRevision": 2}'
```

If a confirmation isn't accepted, open the App in Verily and look under
**Confirmations** for the reason in plain words. If it isn't there, check the
answer your server got.

These catch people out:

- **The participant goes first.** They must link your App and start the action
  in Verily before the time in `occurredAt`. Otherwise the confirmation is
  refused, for example with `unknown_subject`, `unknown_attempt`, or
  `occurred_outside_window`.
- **Send the confirmation soon.** It's refused more than 24 hours after
  `occurredAt`, and once the action is paused, full or past its end. For a
  daily action it also has to arrive within two hours after the day of
  `occurredAt` ends, in the action's time zone. Only the answer to a question from
  Verily, which names its `attempt`, [may come later](platform.md#verification-push-or-pull).
- **You can't confirm yourself.** Test with a second account.
- **An `eventId` is answered once.** Use a new one after you fix a refused
  confirmation. Send the same one again only to repeat a request whose answer
  you lost.
- **Every save raises the revision, and so does publishing.** Funding and
  pausing don't change it. If you get a 409 `revision_conflict`, read the action
  again and use the `revision` in the answer.
- **A published action can't be edited, in the API or in the app.** Posting its
  `actionKey` again answers 409 `invalid_state`. Use a new `actionKey` for the
  new version. A draft whose funding has started is fixed too, and answers 422
  `reward_terms_locked`. If no money was locked, Verily unlocks it by itself. That
  usually takes less than a quarter of an hour. Its creator can also open it in
  Verily after five minutes.
- **Publish before the reward ends.** After that, publishing the draft answers
  422 `reward_ended`, because a published action can't get a new reward. Its
  creator can still publish it without one in Verily, unless it has closed. Then
  post a new action. A paused action isn't refused.
- **The API doesn't report uptake.** Count the confirmations that were accepted,
  or read [the numbers in Verily](#see-who-takes-it-up).

You don't need a webhook for any of this, because the answer to each confirmation
says where the attempt stands. If you add one,
[check the signature](platform.md#check-a-webhooks-signature) on every call. See
[outbound events](platform.md#outbound-events) for what arrives.

## Do it with an agent

An agent can do most of the work. There are two ways, and they make different
kinds of action, so pick the one that fits:

|                           | [MCP](mcp.md)                                                                                      | [The API](#do-it-through-the-api)                                                           |
| ------------------------- | -------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| It acts as                | You, after you allow it on a consent page                                                          | Your App, with its key                                                                      |
| It can                    | Prepare a new action, an edit, a publish, a pause, or a resume. You confirm each one on your phone | Create, read, publish, and pause your App's actions, and confirm people, without asking you |
| It can't                  | Change anything until you confirm it, or see proof, money, or your wallet                          | Use a photo, a place, or any other phone proof, or set a reward                             |
| Use it for an action that | Verily checks, like the climb                                                                      | Your own software confirms, like the guided walk                                            |

Some steps always need a person:

- Funding a reward needs your wallet, in your browser or on your Android phone.
  Ending it early and taking back what's left need the same wallet, on your Android
  phone.
- Publishing a draft whose reward has ended is done in Verily, because it goes
  live without the reward. If it has closed too, post a new action instead.
- Registering an App and adding its return address are done in Verily.
- Deciding an appeal and showing a venue code are done in Verily.
- Doing an action takes a person with a phone.

### Over MCP

[Connect your agent to Verily](mcp.md#connect-an-agent) and select **Allow
preparing actions**. Everything the agent prepares waits until you confirm it in
the Verily app, on an iPhone or an Android phone.

1. **Tell the agent what you want.** Give it the exact place, what people do,
   what would prove it, what one completion pays, how many people can be paid,
   and when it ends. It should ask for anything that's missing.
2. **The agent writes the action and checks it.** `check_action` applies the
   same rules as the form and saves nothing.
3. **The agent proposes it.** `propose_new_action` gives it a QR code and a link
   to show you. Nothing in your account has changed yet.
4. **You read it on your phone.** Scan the code with **Scan your agent's code**
   in **Settings**, or with the phone's camera. Check the pin, every proof, the
   dates, and the total you would lock in escrow. Then select **Confirm** or
   **Decline**.
5. **You fund it.** An action with a reward is always saved as a draft first.
   Select **Fund the reward** on your Android phone, or open the draft from
   **Create** in a browser that has a wallet. Then follow
   [step 7](#7-save-fund-and-publish) from **Fund reward**.
6. **Publish it.** Funding doesn't put it live. Select **Publish** in Verily, or
   ask the agent to call `propose_publish` and confirm that on your phone too.
   Verily refuses that call until the reward is funded.
7. **The agent gives you the link to share.** Later, it can read how many
   completions were verified with `get_my_action`. It can't see
   [the other numbers](#see-who-takes-it-up), so read them to it if you want it
   to suggest what to change.

Without a reward, steps 5 and 6 go away: the action is live as soon as you
confirm it, unless you asked for a draft.

A request waits for 24 hours. One agent can have 5 waiting, and all your agents
together can make 20 an hour. They're listed under **Waiting for you** in
**Settings**. You can decline one in a browser, but only the phone app can
confirm it.

**If you see "The action changed since your agent prepared this", nothing was
changed.** You, your App, or another agent changed the action after this agent
read it. The agent sees the request as `outdated`. It has to read the action
again and make a new request.

**If you see "The reward has ended", nothing was published.**
Open the draft and publish it yourself, without the reward. If it has closed
too, post a new action instead.

An agent can edit a draft until you start to fund it, and again once Verily has
seen that no money was locked. After an action is published, an agent can only
prepare a pause, a resume, or a new action. [Tools](mcp.md#tools) lists every
call.

### Through the API

The agent works in your server's code, or runs the calls itself. It follows
[the table of steps](#run-an-action) and does the ones marked "Your server". It
stops and asks you at step 2, if there's a reward, and at step 8. It can read what
each call takes and answers from `/api/v1/openapi.json`, without the key.

Read the `error` code when a call is refused. Six of them need a person:

- `reward_not_funded`: the reward isn't in escrow yet. Fund it, then publish
  again.
- `reward_ended`: the payouts ended before the action was published. Publish it
  in Verily without a reward. If it has closed too, post a new action.
- `reward_ends_before_opening`: payouts end before people have an hour to earn
  one. The agent can send an earlier `opensAt`, or you choose a later end in
  Verily. Once the reward is funded, you can only end it, under **Your reward** in
  Verily, and publish without it.
- `reward_after_closing`: the action's closing date has passed. The agent can send
  a later `closesAt`. Once the reward is funded, that date is fixed: end the
  reward under **Your reward** in Verily, and post a new action.
- `revision_conflict`: the action changed since the agent last read it. The
  agent can read the new revision, but not the description or the reward. Look
  at them in Verily before you publish.
- `invalid_credentials`: Verily doesn't accept the App's key. Check that it's
  the current one. Keys also stop working when the App is revoked, or when the
  account that owns it is closed or disabled.

### Rules for the agent

If you're the agent, follow the steps above and these rules. Over MCP, the
server also sends you its own guide, with a complete example to copy.

- Ask for the exact place. Don't guess coordinates, and say where you got them.
- Say what each proof can't show, so the person can choose.
- Put everything a participant needs in the text they can see.
- Set **Most completions** to the number of payouts, and **Closes** to the day
  the payouts end. Over MCP, `max_verified_completions` goes with `max_payouts`,
  and `closes_at` with `expires_at`.
- Before the person confirms or funds a reward, state the total that will be
  locked, the end date and its time zone, and the date from which they can take
  back what's left. Say that it takes the same wallet, on an Android phone, and
  that nothing comes back by itself.
- Before you publish through the API, show the person the final text and get a
  clear yes. It can't be edited afterwards. Over MCP, they give that yes on
  their phone, and you can't give it for them.
- Over MCP, wait until the person says that they're done, then call
  `get_my_request`. Don't call it more than once every 30 seconds.
- An outcome of `needs_funding` means that the action is saved but not live.
  Tell the person to fund it, and don't propose publishing before they have.
- After `outdated`, call `get_my_action` before you propose again. Take back a
  request that nobody wants any more with `withdraw_my_request`.
- Don't say that an action is live, funded, or paid until Verily says so.
- Don't ask for a password, a sign-in code, or a wallet's recovery phrase.

An App key is different from an MCP connection. Anyone who has the key can
create and publish that App's actions without asking you. Keep it on your server
and don't paste it into a chat.
